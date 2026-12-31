#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock, Weak};
use std::time::{Duration, Instant, SystemTime};

use kvs3_common::fuse16::Fuse16;
use kvs3_common::key::{inst16, key_id_from_offload_into};
use kvs3_common::ns::{sha256_hex, Descriptor};
use kvs3_common::proto::*;
use kvs3_common::s3::http1::{HttpConfig, S3Store};
use kvs3_common::s3::sigv4::{amz_date_from_epoch, epoch_now, Credentials};
use kvs3_common::s3::ObjectStore;
use kvs3_common::snapfmt::{DecodedSnapshot, Filter};
use kvs3_common::xxh3::kv_mac_key_from_secret;
#[cfg(feature = "jemalloc")]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

use pyo3::prelude::*;
use pyo3::types::{PyAny, PyBytes, PyDict, PyTuple};
use serde::Deserialize;
use serde_json::json;

mod breaker;
mod budget;
mod config;
mod fence;
mod flags;
mod frontier;
mod get;
mod kvcat_client;
mod logging;
mod metrics;
mod numa;
mod presence;
mod put;
mod rdma;
mod read_exec;
mod sched;
mod slots;
mod verify;

use breaker::{Breaker, BreakerState};
use budget::Budget;
use config::*;
use frontier::FrontierState;
use kvcat_client::{DeltaExtResult, KvcatClient};
use kvs3_sync::PermitGate;
use metrics::EngineMetrics;
use presence::{PresKey, Presence};
use read_exec::ReadExec;
use slots::SlotRegion;

pub(crate) fn mono_now_ms() -> u64 {
    kvs3_common::clock::now_ms()
}

pub(crate) fn packed_present_flags(
    p: &Presence,
    blob: &[u8],
    offsets: &[u32],
    now: u64,
    for_write: bool,
) -> Result<Vec<u8>, String> {
    let n = validate_packed_offsets(blob.len(), offsets)?;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let seg = &blob[offsets[i] as usize..offsets[i + 1] as usize];
        let present = if for_write {
            p.maybe_present_for_write_raw(seg, now)
        } else {
            p.maybe_present_raw(seg, now)
        };
        out.push(if present { 1 } else { 0 });
    }
    Ok(out)
}

pub(crate) fn packed_absent_flags(
    p: &Presence,
    blob: &[u8],
    offsets: &[u32],
    now: u64,
) -> Result<Vec<u8>, String> {
    let n = validate_packed_offsets(blob.len(), offsets)?;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let seg = &blob[offsets[i] as usize..offsets[i + 1] as usize];
        let absent = p.is_absent_raw(seg, now);
        out.push(if absent { 1 } else { 0 });
    }
    Ok(out)
}

pub(crate) fn packed_contiguous_present(
    p: &Presence,
    blob: &[u8],
    offsets: &[u32],
    start: usize,
    now: u64,
) -> Result<usize, String> {
    let n = validate_packed_offsets(blob.len(), offsets)?;
    let mut count = 0usize;
    for i in start.min(n)..n {
        let seg = &blob[offsets[i] as usize..offsets[i + 1] as usize];
        if !p.maybe_present_raw(seg, now) {
            break;
        }
        count += 1;
    }
    Ok(count)
}

/// Validate packed key offsets: n+1 entries, offsets[0]==0, monotonic and
/// offsets.last() == blob.len(). Returns n.
pub(crate) fn validate_packed_offsets(blob_len: usize, offsets: &[u32]) -> Result<usize, String> {
    if offsets.is_empty() {
        return Err("offsets must contain n+1 entries".into());
    }
    if offsets[0] != 0 {
        return Err("offsets[0] must be 0".into());
    }
    let mut prev = 0u32;
    for (i, &off) in offsets.iter().enumerate() {
        if off < prev {
            return Err(format!("offsets must be monotonic at index {i}"));
        }
        prev = off;
    }
    let last = *offsets.last().unwrap();
    if last as usize != blob_len {
        return Err(format!(
            "offsets last entry {last} != keys length {blob_len}"
        ));
    }
    Ok(offsets.len() - 1)
}

/// Parse n+1 little-endian u32 offsets passed as bytes and split blob into
/// borrowed key slices for the admission/tentative probes.
pub(crate) fn packed_keys_from_bytes<'a>(
    blob: &'a [u8],
    offsets_bytes: &[u8],
) -> Result<Vec<&'a [u8]>, String> {
    if offsets_bytes.len() < 4 || !offsets_bytes.len().is_multiple_of(4) {
        return Err("offsets bytes must be (n+1) little-endian u32".into());
    }
    let offsets: Vec<u32> = offsets_bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    let n = validate_packed_offsets(blob.len(), &offsets)?;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        out.push(&blob[offsets[i] as usize..offsets[i + 1] as usize]);
    }
    Ok(out)
}

pub(crate) const FAIL_OK: u8 = 0;
pub(crate) const FAIL_NOT_FOUND: u8 = 1;
pub(crate) const FAIL_CORRUPT: u8 = 2;
pub(crate) const FAIL_TRANSIENT: u8 = 3;
pub(crate) const FAIL_CANCELLED: u8 = 4;
pub(crate) const FAIL_LOCAL: u8 = 5;
pub(crate) const FAIL_CONFIG: u8 = 6;
/// Policy/claim skip: not a storage-layer failure; Python must not trigger
/// layer-failure backpressure or count bytes (R2-11 / R2-33 / R2-37).
pub(crate) const FAIL_SKIPPED: u8 = 7;

/// AV-01 / CS-01 read/write block reason bitmap. Any non-zero value makes the
/// engine MISS-only; each writer clears only its own bits.
pub(crate) const BLOCK_NONE_HASH: u32 = 1;
pub(crate) const BLOCK_DESCRIPTOR: u32 = 2;
pub(crate) const BLOCK_BUCKET: u32 = 4;
pub(crate) const BLOCK_DUPLICATE: u32 = 8;
pub(crate) const BLOCK_WEIGHTS_UNVERIFIED: u32 = 16;
pub(crate) const BLOCK_WEIGHTS_MISMATCH: u32 = 32;
pub(crate) const BLOCK_FENCED: u32 = 64;

/// Write-only block bits (AV-01).
pub(crate) const WRITE_BLOCK_TEMP_BUCKET: u32 = 1;

/// Lock-free readiness bitmap (DP-15). Each bit has one writer class and is
/// refreshed under the corresponding source lock; hot paths read atomically.
pub(crate) const HOT_READY: u32 = 1 << 0;
pub(crate) const HOT_MISS_ONLY: u32 = 1 << 1;
pub(crate) const HOT_FENCED: u32 = 1 << 2;
pub(crate) const HOT_WRITE_BLOCKED: u32 = 1 << 3;
pub(crate) const HOT_READ_OFF_SRV: u32 = 1 << 4;
pub(crate) const HOT_WRITE_OFF_SRV: u32 = 1 << 5;
pub(crate) const HOT_READ_OFF_HOST: u32 = 1 << 6;
pub(crate) const HOT_WRITE_OFF_HOST: u32 = 1 << 7;
pub(crate) const HOT_READ_BREAKER: u32 = 1 << 8;
pub(crate) const HOT_WRITE_BREAKER: u32 = 1 << 9;
pub(crate) const HOT_EP_DOWN: u32 = 1 << 10;
pub(crate) const HOT_CLOSED: u32 = 1 << 11;
pub(crate) const HOT_FAILED: u32 = 1 << 12;
pub(crate) const HOT_READ_BLOCK: u32 = HOT_MISS_ONLY
    | HOT_FENCED
    | HOT_READ_OFF_SRV
    | HOT_READ_OFF_HOST
    | HOT_READ_BREAKER
    | HOT_EP_DOWN
    | HOT_CLOSED
    | HOT_FAILED;
pub(crate) const HOT_WRITE_BLOCK: u32 = HOT_MISS_ONLY
    | HOT_FENCED
    | HOT_WRITE_BLOCKED
    | HOT_READ_OFF_SRV
    | HOT_WRITE_OFF_SRV
    | HOT_READ_OFF_HOST
    | HOT_WRITE_OFF_HOST
    | HOT_WRITE_BREAKER
    | HOT_EP_DOWN
    | HOT_CLOSED
    | HOT_FAILED;

pub(crate) const FRONTIER_COUNTS_CAP: usize = 4096;
pub(crate) const PENDING_PUBLISHES_CAP: usize = 4096;
pub(crate) const PENDING_RELEASES_CAP: usize = 4096;
pub(crate) const REPORT_BUF_CAP: usize = 4096;
/// Per-second successful-GET access reports buffered per engine instance.
/// 16384 covers 16k GET/s/instance at 20MiB deployments with huge headroom;
/// worst-case memory is ~640KB (inline 36-byte keys, no per-object String).
/// Overflow is counted (report_access_dropped)
/// instead of silently dropped; >16k GET/s requires the ring/packed report
/// follow-up described in R3_RESIDUAL_EVALUATION.
pub(crate) const REPORT_ACCESS_CAP: usize = 16_384;
pub(crate) const KEY_COOLDOWN_DEFAULT_MS: u64 = 60_000;

/// W8 scratch prefetch cache limits. Entries (including in-flight reservations)
/// are bounded both by count and by row_bytes * entries so concurrent prefetch
/// requests cannot amplify engine memory use unboundedly.
pub(crate) const PREFETCH_TTL: Duration = Duration::from_secs(10);
pub(crate) const PREFETCH_MAX_ENTRIES: usize = 64;
pub(crate) const PREFETCH_MAX_BYTES: usize = 256 * 1024 * 1024;
/// Window covering the server's RDMA transfer timeout plus release margin.
/// Uncertain RDMA GET/PUT outcomes must always wait this full window before a
/// slot/buffer may be reused: RustFS NIXL S3-over-RDMA is server-initiated
/// and the client has no NIXL transfer descriptor/batch completion to submit,
/// so the server may still be reading/writing the registered slot memory.
/// Never shorten this wait.
pub(crate) fn rdma_uncertain_wait_ms(cfg: &EngineConfig) -> u64 {
    cfg.rdma
        .transfer_timeout_ms
        .saturating_add(cfg.rdma.release_margin_ms)
}

/// Presence delta compaction: refetch/reapply a snapshot once enough deltas
/// accumulate (max(4096, filter_keys/4)) or periodically when deltas exist.
pub(crate) const PRESENCE_COMPACT_MIN_DELTA: usize = 4096;
pub(crate) const PRESENCE_COMPACT_MAX_AGE_S: u64 = 600;
/// Publish batching and exponential retry backoff constants.
pub(crate) const PUBLISH_BATCH_MAX_OBJS: usize = 500;
pub(crate) const PUBLISH_BATCH_MAX_BYTES: usize = 1024 * 1024;
pub(crate) const PUBLISH_BACKOFF_INITIAL_MS: u64 = 500;
pub(crate) const PUBLISH_BACKOFF_MAX_MS: u64 = 30_000;

pub(crate) fn should_compact_presence(delta_len: usize, filter_keys: u64, age: Duration) -> bool {
    if delta_len == 0 {
        return false;
    }
    let threshold = PRESENCE_COMPACT_MIN_DELTA.max((filter_keys / 4) as usize);
    delta_len >= threshold || age >= Duration::from_secs(PRESENCE_COMPACT_MAX_AGE_S)
}

/// Exponential publish retry backoff: 500ms, 1s, 2s ... capped at 30s.
pub(crate) fn next_publish_backoff_ms(current_ms: u64) -> u64 {
    if current_ms == 0 {
        PUBLISH_BACKOFF_INITIAL_MS
    } else {
        current_ms.saturating_mul(2).min(PUBLISH_BACKOFF_MAX_MS)
    }
}

/// Approximate serialized JSON size of one ObjMeta for publish batch limits.
pub(crate) fn estimate_obj_meta_bytes(o: &ObjMeta) -> usize {
    o.key.len() + o.parent.len() + o.class.len() + o.xxh3.len() + 64
}

/// Count and logical bytes of publish ObjMeta entries dropped by a bounded
/// queue/selection operation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PublishDropInfo {
    pub count: u64,
    pub bytes: u64,
}

/// Merge incoming publishes into a bounded queue keyed by (ns, key).
/// When incoming_is_newer is true the incoming ObjMeta replaces an existing
/// entry (later queue order wins); otherwise an existing entry wins (used when
/// requeueing an older failed batch while newer publishes arrived).
pub(crate) fn merge_publish_into_with_drops(
    queue: &mut Vec<(String, ObjMeta)>,
    incoming: Vec<(String, ObjMeta)>,
    incoming_is_newer: bool,
) -> PublishDropInfo {
    let mut drops = PublishDropInfo::default();
    for (ns, o) in incoming {
        let existing = queue
            .iter()
            .position(|(qns, qo)| *qns == ns && qo.key == o.key);
        if let Some(pos) = existing {
            if incoming_is_newer {
                queue[pos].1 = o;
            }
        } else if queue.len() < PENDING_PUBLISHES_CAP {
            queue.push((ns, o));
        } else {
            drops.count += 1;
            drops.bytes += o.len as u64;
        }
    }
    drops
}

/// Compatibility wrapper returning the dropped entry count.
pub(crate) fn merge_publish_into(
    queue: &mut Vec<(String, ObjMeta)>,
    incoming: Vec<(String, ObjMeta)>,
    incoming_is_newer: bool,
) -> u64 {
    merge_publish_into_with_drops(queue, incoming, incoming_is_newer).count
}

/// Collapse duplicate (ns, key) entries keeping the later ObjMeta (queue order
/// is newest), without changing distinct-key capacity or dropping entries.
pub(crate) fn dedupe_publish_queue(queue: Vec<(String, ObjMeta)>) -> Vec<(String, ObjMeta)> {
    let mut out: Vec<(String, ObjMeta)> = Vec::with_capacity(queue.len());
    for (ns, o) in queue {
        if let Some(pos) = out
            .iter()
            .position(|(qns, qo)| *qns == ns && qo.key == o.key)
        {
            out[pos].1 = o;
        } else {
            out.push((ns, o));
        }
    }
    out
}

/// Select one bounded publish batch for ns_id: at most
/// PUBLISH_BATCH_MAX_OBJS entries and ~PUBLISH_BATCH_MAX_BYTES estimated
/// serialized bytes, always taking at least one matching entry. Remaining
/// entries keep their original order. Stale-ns entries are dropped and both
/// their count and logical bytes are returned.
pub(crate) fn select_publish_batch_with_limits(
    orig: Vec<(String, ObjMeta)>,
    ns_id: &str,
    max_objs: usize,
    max_bytes: usize,
) -> (Vec<ObjMeta>, Vec<(String, ObjMeta)>, PublishDropInfo) {
    let mut matched: Vec<ObjMeta> = Vec::new();
    let mut matched_bytes = 0usize;
    let mut keep: Vec<(String, ObjMeta)> = Vec::with_capacity(orig.len());
    let mut stale = PublishDropInfo::default();
    let mut batch_full = false;
    for (ns, o) in orig {
        if ns != ns_id {
            stale.count += 1;
            stale.bytes += o.len as u64;
            continue;
        }
        let est = estimate_obj_meta_bytes(&o);
        let can_take = !batch_full
            && (matched.is_empty()
                || (matched.len() < max_objs && matched_bytes.saturating_add(est) <= max_bytes));
        if can_take {
            matched_bytes = matched_bytes.saturating_add(est);
            matched.push(o);
        } else {
            batch_full = true;
            keep.push((ns, o));
        }
    }
    (matched, keep, stale)
}

pub(crate) fn select_publish_batch_with_drops(
    orig: Vec<(String, ObjMeta)>,
    ns_id: &str,
) -> (Vec<ObjMeta>, Vec<(String, ObjMeta)>, PublishDropInfo) {
    select_publish_batch_with_limits(orig, ns_id, PUBLISH_BATCH_MAX_OBJS, PUBLISH_BATCH_MAX_BYTES)
}

/// Compatibility wrapper returning the stale-ns dropped entry count.
pub(crate) fn select_publish_batch(
    orig: Vec<(String, ObjMeta)>,
    ns_id: &str,
) -> (Vec<ObjMeta>, Vec<(String, ObjMeta)>, u64) {
    let (matched, keep, stale) = select_publish_batch_with_drops(orig, ns_id);
    (matched, keep, stale.count)
}

/// Format an offload key id on the stack and pass the borrowed &str to `f`.
/// Zero heap allocations on the valid-key path.
pub(crate) fn with_key_id<R>(key: &[u8], f: impl FnOnce(&str) -> R) -> Option<R> {
    let mut buf = [0u8; 176];
    let n = key_id_from_offload_into(key, &mut buf).ok()?;
    let s = std::str::from_utf8(&buf[..n]).ok()?;
    Some(f(s))
}

pub(crate) fn key_id_string(key: &[u8]) -> Option<String> {
    with_key_id(key, |s| s.to_string())
}

/// Absolute system monotonic clock in seconds, same domain as Python
/// time.monotonic() on Linux (DP-01).
pub(crate) fn mono_finished_at() -> f64 {
    #[cfg(target_os = "macos")]
    const CLK: libc::clockid_t = libc::CLOCK_UPTIME_RAW;
    #[cfg(not(target_os = "macos"))]
    const CLK: libc::clockid_t = libc::CLOCK_MONOTONIC;
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: ts is a valid writable pointer and CLK is always available on
    // the target platforms.
    unsafe {
        libc::clock_gettime(CLK, &mut ts);
    }
    ts.tv_sec as f64 + ts.tv_nsec as f64 * 1e-9
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Ok,
    Partial,
    Stopped,
    Infeasible,
    QueueExpired,
    NoFirstByte,
    TransferTimeout,
    Skipped,
    Cancelled,
    Error,
}

impl Outcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Outcome::Ok => "ok",
            Outcome::Partial => "partial",
            Outcome::Stopped => "stopped",
            Outcome::Infeasible => "infeasible",
            Outcome::QueueExpired => "queue_expired",
            Outcome::NoFirstByte => "no_first_byte",
            Outcome::TransferTimeout => "transfer_timeout",
            Outcome::Skipped => "skipped",
            Outcome::Cancelled => "cancelled",
            Outcome::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JobKind {
    Load,
    Store,
}

#[derive(Debug, Clone)]
pub(crate) struct CompletionData {
    pub job_id: u64,
    pub ok: Vec<bool>,
    pub failures: Vec<u8>,
    pub outcome: Outcome,
    pub kind: JobKind,
    pub bytes: u64,
    pub seconds: f64,
    pub queue_seconds: f64,
    pub service_seconds: f64,
    pub retries: u32,
    pub finished_at: f64,
    pub release_token: u64,
}

/// Classify a finished job's outcome from its row codes (DP-01).
pub(crate) fn classify(
    kind: JobKind,
    codes: &[u8],
    deadline_hit: bool,
    hint: Option<Outcome>,
) -> Outcome {
    if let Some(h) = hint {
        return h;
    }
    let n = codes.len();
    let count = |c: u8| codes.iter().filter(|&&x| x == c).count();
    let (ok, cancelled, skipped) = (count(FAIL_OK), count(FAIL_CANCELLED), count(FAIL_SKIPPED));
    let bad = n - ok - cancelled - skipped;
    if ok == n {
        return Outcome::Ok;
    }
    match kind {
        JobKind::Load if deadline_hit && cancelled > 0 => Outcome::TransferTimeout,
        JobKind::Load if ok > 0 => Outcome::Partial,
        JobKind::Load if cancelled == n => Outcome::Cancelled,
        JobKind::Load => Outcome::Error,
        JobKind::Store if ok > 0 => Outcome::Partial,
        JobKind::Store if bad > 0 => Outcome::Error,
        JobKind::Store if cancelled > 0 => Outcome::Cancelled,
        JobKind::Store => Outcome::Skipped,
    }
}

/// Single construction point for CompletionData (DP-01).
#[allow(clippy::too_many_arguments)]
pub(crate) fn complete(
    kind: JobKind,
    job_id: u64,
    submitted: Instant,
    started: Option<Instant>,
    ok: Vec<bool>,
    failures: Vec<u8>,
    bytes: u64,
    deadline_hit: bool,
    hint: Option<Outcome>,
    release_token: u64,
) -> CompletionData {
    let outcome = classify(kind, &failures, deadline_hit, hint);
    let seconds = submitted.elapsed().as_secs_f64();
    let (queue_seconds, service_seconds) = match started {
        Some(st) => (
            st.saturating_duration_since(submitted).as_secs_f64(),
            st.elapsed().as_secs_f64(),
        ),
        None => (seconds, 0.0),
    };
    CompletionData {
        job_id,
        ok,
        failures,
        outcome,
        kind,
        bytes,
        seconds,
        queue_seconds,
        service_seconds,
        retries: 0,
        finished_at: mono_finished_at(),
        release_token,
    }
}

/// One published object kept for timeline/fork replay (§3.4).
#[derive(Clone)]
pub(crate) struct PublishedEntry {
    pub ns: String,
    pub seq: u64,
    pub obj: ObjMeta,
}

/// Ensures a submit entry point always yields exactly one completion item
/// even if a panic unwinds before the job reaches the queue/executor (AV-06).
pub(crate) struct CompletionDebt {
    inner: Arc<EngineInner>,
    job: u64,
    n: usize,
    kind: JobKind,
    submitted: Instant,
    paid: bool,
}

impl CompletionDebt {
    pub(crate) fn new(
        inner: Arc<EngineInner>,
        job: u64,
        n: usize,
        kind: JobKind,
        submitted: Instant,
    ) -> Self {
        Self {
            inner,
            job,
            n,
            kind,
            submitted,
            paid: false,
        }
    }

    pub(crate) fn pay(&mut self) {
        self.paid = true;
    }
}

impl Drop for CompletionDebt {
    fn drop(&mut self) {
        if self.paid {
            return;
        }
        let code = match self.kind {
            JobKind::Load => FAIL_LOCAL,
            JobKind::Store => FAIL_SKIPPED,
        };
        let comp = complete(
            self.kind,
            self.job,
            self.submitted,
            None,
            vec![false; self.n],
            vec![code; self.n],
            0,
            false,
            Some(Outcome::Error),
            0,
        );
        self.inner.push_completion(comp);
    }
}

/// Only explicit server errors or missing replies are write-breaker samples;
/// cancellation, expiry, skips and configuration errors are not (DP-02).
pub(crate) fn note_put(inner: &EngineInner, code: u8, rows: u64, elapsed_s: f64) {
    let (sample, result) = match code {
        FAIL_OK => (Some(true), "written"),
        FAIL_TRANSIENT => (Some(false), "error"),
        FAIL_CANCELLED => (None, "cancelled"),
        FAIL_SKIPPED => return,
        _ => (None, "error"),
    };
    if let Some(ok) = sample {
        let now_s = mono_now_ms() as f64 / 1000.0;
        inner
            .write_breaker
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .record(now_s, ok, elapsed_s);
    }
    inner.metrics.write_rows(result, rows);
}

/// Borrow one segment of a packed key arena. Out-of-range/invalid offsets
/// return an empty slice defensively (callers validate offsets at submit).
pub(crate) fn packed_segment<'a>(blob: &'a [u8], offsets: &[u32], idx: usize) -> &'a [u8] {
    let (Some(&start), Some(&end)) = (offsets.get(idx), offsets.get(idx + 1)) else {
        return &[];
    };
    let (start, end) = (start as usize, end as usize);
    if start > end || end > blob.len() {
        return &[];
    }
    &blob[start..end]
}

/// Pack owned key byte strings into one contiguous arena plus n+1 offsets.
pub(crate) fn pack_keys(keys: Vec<Vec<u8>>) -> (Vec<u8>, Vec<u32>) {
    let total: usize = keys.iter().map(|k| k.len()).sum();
    let mut blob = Vec::with_capacity(total);
    let mut offsets = Vec::with_capacity(keys.len() + 1);
    offsets.push(0u32);
    for k in keys {
        blob.extend_from_slice(&k);
        offsets.push(blob.len() as u32);
    }
    (blob, offsets)
}

/// Validate packed GET inputs: keys/parents offset layouts and matching
/// slots/pos/parents lengths. Returns the key count n.
pub(crate) fn validate_get_packed_layout(
    slots_len: usize,
    pos_len: usize,
    keys_blob_len: usize,
    key_offsets: &[u32],
    parents_blob_len: usize,
    parent_offsets: &[u32],
) -> Result<usize, String> {
    let nk = validate_packed_offsets(keys_blob_len, key_offsets)?;
    let np = validate_packed_offsets(parents_blob_len, parent_offsets)?;
    if slots_len != nk {
        return Err(format!("slots length {slots_len} != keys length {nk}"));
    }
    if pos_len != nk {
        return Err(format!("pos length {pos_len} != keys length {nk}"));
    }
    if np != nk {
        return Err(format!("parents length {np} != keys length {nk}"));
    }
    Ok(nk)
}

#[derive(Debug, Clone)]
pub(crate) struct GetJob {
    pub job_id: u64,
    /// Hashed request id for correlation in structured logs (C056).
    pub req16: String,
    pub slots: Vec<i32>,
    pub keys_blob: Vec<u8>,
    pub key_offsets: Vec<u32>,
    pub pos: Vec<u32>,
    pub parents_blob: Vec<u8>,
    pub parent_offsets: Vec<u32>,
    pub deadline: Instant,
    pub submitted: Instant,
    pub remaining_bytes: f64,
}

impl GetJob {
    pub fn len(&self) -> usize {
        self.key_offsets.len().saturating_sub(1)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn key(&self, idx: usize) -> &[u8] {
        packed_segment(&self.keys_blob, &self.key_offsets, idx)
    }

    pub fn parent(&self, idx: usize) -> &[u8] {
        packed_segment(&self.parents_blob, &self.parent_offsets, idx)
    }
}

const META_INLINE_CAP: usize = 80;

/// Inline string storage for per-key PUT metadata. Canonical kid strings are
/// <= 78 bytes for 32-byte block hashes, so the typed FFI path builds metadata
/// with zero per-key heap allocations; longer legacy JSON values spill to heap.
#[derive(Clone)]
pub(crate) enum PutMetaStr {
    Inline { len: u8, buf: [u8; META_INLINE_CAP] },
    Heap(String),
}

impl PutMetaStr {
    pub fn from_text(s: &str) -> Self {
        let b = s.as_bytes();
        if b.len() <= META_INLINE_CAP {
            let mut buf = [0u8; META_INLINE_CAP];
            buf[..b.len()].copy_from_slice(b);
            Self::Inline {
                len: b.len() as u8,
                buf,
            }
        } else {
            Self::Heap(s.to_owned())
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Inline { len, buf } => std::str::from_utf8(&buf[..*len as usize]).unwrap_or(""),
            Self::Heap(s) => s.as_str(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.as_str().is_empty()
    }
}

impl PartialEq for PutMetaStr {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for PutMetaStr {}

impl std::fmt::Debug for PutMetaStr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PutMetaItem {
    pub key: PutMetaStr,
    pub pos: u32,
    pub parent: PutMetaStr,
    pub class: PutMetaStr,
}

/// Validate typed PUT input lengths before building metadata.
pub(crate) fn validate_typed_put_lengths(
    slots_len: usize,
    pos_len: usize,
    parents_len: usize,
    keys_len: usize,
) -> Result<(), String> {
    if slots_len != keys_len {
        return Err("slots and keys length mismatch".into());
    }
    if pos_len != keys_len {
        return Err(format!("pos length {pos_len} != keys length {keys_len}"));
    }
    if parents_len != keys_len {
        return Err(format!(
            "parents length {parents_len} != keys length {keys_len}"
        ));
    }
    Ok(())
}

/// Build one typed PUT metadata item without heap allocations for kid strings.
/// Invalid raw keys keep an empty key id so run_put_job reports FAIL_LOCAL,
/// matching the legacy submit_put behavior.
pub(crate) fn typed_put_meta_item(
    idx: usize,
    key: &[u8],
    pos: u32,
    parent: &[u8],
    class: &str,
) -> Result<PutMetaItem, String> {
    let key_id =
        with_key_id(key, PutMetaStr::from_text).unwrap_or_else(|| PutMetaStr::from_text(""));
    let parent_id = if parent.is_empty() {
        PutMetaStr::from_text("-")
    } else {
        match with_key_id(parent, PutMetaStr::from_text) {
            Some(p) => p,
            None => return Err(format!("invalid parent key at index {idx}")),
        }
    };
    Ok(PutMetaItem {
        key: key_id,
        pos,
        parent: parent_id,
        class: PutMetaStr::from_text(class),
    })
}

#[derive(Debug, Clone)]
pub(crate) struct PutJob {
    pub job_id: u64,
    pub slots: Vec<i32>,
    pub keys: Vec<Vec<u8>>,
    pub meta: Vec<PutMetaItem>,
    pub ns_id: String,
    pub deadline: Instant,
    pub submitted: Instant,
}

pub(crate) struct QueueState {
    pub reads: Vec<GetJob>,
    pub puts: VecDeque<PutJob>,
    pub active_jobs: usize,
    pub active_reads: usize,
    pub active_puts: usize,
}

#[derive(Default)]
pub(crate) struct ReportBuffer {
    /// Compact presence keys (canonical 36-byte offload keys are inline,
    /// zero heap allocation on the GET success path); formatted to kid strings
    /// only by the 1 Hz report loop.
    pub access: Vec<PresKey>,
    pub absent: Vec<AbsentReport>,
    pub corrupt: Vec<AbsentReport>,
}

/// DP-15 pending publish queue: O(1) same-key replacement indexed by
/// (ns, key), bounded at PENDING_PUBLISHES_CAP. Legacy Vec-style helpers are
/// preserved through small adapters for diagnostics/tests.
pub(crate) struct PendingPublishes {
    q: kvs3_sync::PublishQueue<(String, String), ObjMeta, std::collections::hash_map::RandomState>,
}

impl PendingPublishes {
    pub(crate) fn new() -> Self {
        Self {
            q: kvs3_sync::PublishQueue::new(PENDING_PUBLISHES_CAP, "engine"),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.q.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.q.is_empty()
    }

    pub(crate) fn clear(&mut self) {
        self.q.clear();
    }

    /// Insert one (ns, meta); returns false when at capacity.
    pub(crate) fn push(&mut self, ns: &str, obj: ObjMeta) -> bool {
        let key = (ns.to_string(), obj.key.clone());
        self.q.push(key, obj)
    }

    pub(crate) fn obj(&self, index: usize) -> Option<&ObjMeta> {
        self.q.get(index).map(|(_, v)| v)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, &ObjMeta)> {
        self.q.iter().map(|((ns, _), v)| (ns.as_str(), v))
    }

    /// Drain every queued (ns, meta) pair in FIFO order for batch selection.
    pub(crate) fn take_all(&mut self) -> Vec<(String, ObjMeta)> {
        self.q
            .drain_all()
            .into_iter()
            .map(|((ns, _), v)| (ns, v))
            .collect()
    }

    /// Rebuild from a keep vector preserving FIFO order.
    pub(crate) fn load(&mut self, keep: Vec<(String, ObjMeta)>) {
        self.clear();
        for (ns, obj) in keep {
            self.push(&ns, obj);
        }
    }

    /// Requeue a failed older batch; newer queued values win collisions.
    /// Returns number dropped because the queue filled.
    pub(crate) fn requeue(&mut self, ns: &str, objs: Vec<ObjMeta>) -> PublishDropInfo {
        let batch: Vec<((String, String), ObjMeta)> = objs
            .into_iter()
            .map(|o| ((ns.to_string(), o.key.clone()), o))
            .collect();
        let dropped = self.q.requeue(batch);
        let mut info = PublishDropInfo::default();
        for (_, o) in dropped {
            info.count += 1;
            info.bytes += o.len as u64;
        }
        info
    }
}

impl Default for PendingPublishes {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) struct ControlState {
    pub seq: u64,
    pub report_buf: ReportBuffer,
    pub pending_publishes: PendingPublishes,
    pub pending_releases: Vec<(String, String)>,
    pub local_epoch: u64,
    pub local_generation: String,
    pub observed_epoch: u64,
    pub observed_generation: String,
    pub drain_counter: u64,
    /// Epoch/generation observed at the time of the most recent drain/fence.
    /// A switch is only allowed when this matches the newer target; it is not
    /// a sticky permit (R2-28).
    pub drained_for: Option<(u64, String)>,
    pub switch_target: Option<(u64, String)>,
    /// CS-05 full weights identity for the pending switch.
    pub switch_weights_id: Option<crate::fence::WeightsId>,
    pub switch_pending: bool,
    pub switch_in_flight: bool,
    pub switch_attempts: u32,
    pub switch_last_error: String,
    pub switch_retry_at: Option<Instant>,
    pub none_hash_mismatch: bool,
    pub last_weights_version: Option<String>,
    /// CS-05 state: file sequence/armed/verified/open/baseline signature.
    pub weights_file_no: u64,
    pub weights_last_text: Option<String>,
    pub weights_armed: Option<u64>,
    pub weights_verified: Option<crate::fence::Verified>,
    pub weights_open: Option<crate::fence::Open>,
    pub weights_baseline_sig: Option<Vec<u8>>,
    pub weights_last_sig: Option<Vec<u8>>,
    pub weights_disk_dirty: bool,
    pub weights_state: u32,
    /// Successful heartbeat observation; cleared by fence_drain until the
    /// next heartbeat reply.
    pub weights_epoch_obs: Option<(u64, String)>,
    pub read_enabled: bool,
    pub write_enabled: bool,
    pub fenced: bool,
    pub switch_read_ok: bool,
    pub switch_write_ok: bool,
    pub s3: Option<Arc<S3Store>>,
    pub kvcat: Option<Arc<KvcatClient>>,
    /// Raw configured MAC secret (kept for PUT job derivation and stats).
    pub mac_key: Option<Vec<u8>>,
    /// Pre-derived MAC key (SHA-256 of the secret), computed once at engine
    /// construction so per-GET verification does not re-hash the secret.
    pub mac_key_derived: Option<[u8; 32]>,
    pub catalog_down_start: Option<Instant>,
    pub creds_mtime: Option<SystemTime>,
    pub creds_mtime_set: bool,
    pub config_error_logged: bool,
    /// True when kvcat's register response echoed the bf16 capability.
    pub bf16_negotiated: bool,
}

impl Default for ControlState {
    fn default() -> Self {
        Self {
            seq: 0,
            report_buf: ReportBuffer::default(),
            pending_publishes: PendingPublishes::new(),
            pending_releases: Vec::new(),
            local_epoch: 0,
            local_generation: String::new(),
            observed_epoch: 0,
            observed_generation: String::new(),
            drain_counter: 0,
            drained_for: None,
            switch_target: None,
            switch_weights_id: None,
            switch_pending: false,
            switch_in_flight: false,
            switch_attempts: 0,
            switch_last_error: String::new(),
            switch_retry_at: None,
            none_hash_mismatch: false,
            last_weights_version: None,
            weights_file_no: 0,
            weights_last_text: None,
            weights_armed: None,
            weights_verified: None,
            weights_open: None,
            weights_baseline_sig: None,
            weights_last_sig: None,
            weights_disk_dirty: false,
            weights_state: 0,
            weights_epoch_obs: None,
            read_enabled: true,
            write_enabled: true,
            fenced: false,
            switch_read_ok: true,
            switch_write_ok: true,
            s3: None,
            kvcat: None,
            mac_key: None,
            mac_key_derived: None,
            catalog_down_start: None,
            creds_mtime: None,
            creds_mtime_set: false,
            config_error_logged: false,
            bf16_negotiated: false,
        }
    }
}

/// W8 prefetch entry state. In-flight entries still reserve row_bytes of the
/// cache byte budget so concurrent submissions are bounded.
#[derive(Clone)]
pub(crate) enum PrefetchState {
    InFlight,
    Ready { data: Arc<Vec<u8>> },
}

#[derive(Clone)]
pub(crate) struct PrefetchEntry {
    pub state: PrefetchState,
    pub ns_id: String,
    pub expires_at: Instant,
    pub req_id: String,
    /// Unique per-entry token so a stale task cannot overwrite a newer entry
    /// for the same key after clear_prefetch/resubmit.
    pub token: u64,
}

/// Outcome of consulting the prefetch cache from the normal GET path.
pub(crate) enum PrefetchTake {
    Miss,
    InFlight,
    Ready(Arc<Vec<u8>>),
    /// Present but expired (already purged), wrong namespace or wrong length;
    /// the entry was discarded and the normal S3 GET must run.
    Discard,
}

pub(crate) struct PrefetchCache {
    pub entries: HashMap<Vec<u8>, PrefetchEntry>,
    /// Bumped on global invalidation (ns switch, drain, close). Tasks capture
    /// the epoch and discard results if it changed.
    pub epoch: u64,
    pub next_token: u64,
    pub row_bytes: usize,
}

impl PrefetchCache {
    pub(crate) fn new(row_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            epoch: 0,
            next_token: 0,
            row_bytes,
        }
    }

    pub(crate) fn purge_expired(&mut self, now: Instant) -> usize {
        let before = self.entries.len();
        self.entries.retain(|_, e| e.expires_at > now);
        before - self.entries.len()
    }

    pub(crate) fn used_bytes(&self) -> usize {
        // Ready entries always hold exactly row_bytes (validated before use);
        // in-flight entries reserve the same amount.
        self.entries.len().saturating_mul(self.row_bytes)
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.epoch = self.epoch.wrapping_add(1);
    }

    pub(crate) fn clear_req(&mut self, req_id: &str) {
        self.entries.retain(|_, e| e.req_id != req_id);
    }

    /// Reserve room for one new row-sized entry by evicting the earliest
    /// expiring Ready entries. In-flight entries are never evicted because
    /// their task still owns a pending row-sized allocation. Returns false
    /// when the new entry cannot fit and the prefetch must be skipped.
    pub(crate) fn make_room(&mut self, now: Instant) -> bool {
        self.purge_expired(now);
        let bytes = self.row_bytes;
        if bytes > PREFETCH_MAX_BYTES {
            return false;
        }
        loop {
            let too_many = self.entries.len() >= PREFETCH_MAX_ENTRIES;
            let too_big = self.used_bytes().saturating_add(bytes) > PREFETCH_MAX_BYTES;
            if !too_many && !too_big {
                return true;
            }
            let victim = self
                .entries
                .iter()
                .filter(|(_, e)| matches!(e.state, PrefetchState::Ready { .. }))
                .min_by_key(|(_, e)| e.expires_at)
                .map(|(k, _)| k.clone());
            match victim {
                Some(k) => {
                    self.entries.remove(&k);
                }
                None => return false,
            }
        }
    }

    pub(crate) fn has_live_key(&mut self, key: &[u8], ns_id: &str, now: Instant) -> bool {
        self.purge_expired(now);
        match self.entries.get(key) {
            Some(e) if e.ns_id == ns_id && e.expires_at > now => true,
            Some(_) => {
                // Stale namespace or expired entry: discard and allow a fresh
                // reservation for the current namespace.
                self.entries.remove(key);
                false
            }
            None => false,
        }
    }

    pub(crate) fn insert_in_flight(
        &mut self,
        key: Vec<u8>,
        ns_id: String,
        req_id: String,
        now: Instant,
        token: u64,
    ) {
        self.entries.insert(
            key,
            PrefetchEntry {
                state: PrefetchState::InFlight,
                ns_id,
                expires_at: now + PREFETCH_TTL,
                req_id,
                token,
            },
        );
    }

    pub(crate) fn take_ready(&mut self, key: &[u8], ns_id: &str, now: Instant) -> PrefetchTake {
        self.purge_expired(now);
        let Some(e) = self.entries.get(key) else {
            return PrefetchTake::Miss;
        };
        if e.ns_id != ns_id {
            self.entries.remove(key);
            return PrefetchTake::Discard;
        }
        match &e.state {
            PrefetchState::InFlight => PrefetchTake::InFlight,
            PrefetchState::Ready { data } => {
                if data.len() != self.row_bytes {
                    self.entries.remove(key);
                    return PrefetchTake::Discard;
                }
                let data = data.clone();
                self.entries.remove(key);
                PrefetchTake::Ready(data)
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct CredRefreshState {
    last_ms: Option<u64>,
}

#[derive(Default)]
pub(crate) struct RdmaDegradeState {
    consecutive_failures: u32,
    degraded: bool,
    degraded_until_ms: u64,
}

pub(crate) struct EngineInner {
    pub cfg: EngineConfig,
    /// Serializes block/write_block updates with the derived HOT_MISS_ONLY /
    /// HOT_WRITE_BLOCKED hot bits (DP-15 readiness bitmap).
    pub avail_lock: Mutex<()>,
    /// Single-flight/cooldown state for S3 credential refresh (DP-06 §7).
    pub creds_refresh: Mutex<CredRefreshState>,
    /// EN-14 histogram sample rings (object_seconds / request_seconds sids).
    pub sample_rings: metrics::SampleRings,
    /// Monotonic generation counter exposed in stats_frame headers.
    pub frame_gen: AtomicU64,
    pub ns: RwLock<NsInfo>,
    pub row_bytes: usize,
    pub presence: RwLock<Presence>,
    pub breaker: Mutex<Breaker>,
    pub write_breaker: Mutex<Breaker>,
    pub ready: AtomicBool,
    /// DP-15 lock-free readiness bitmap (mirror of slow-path state).
    pub hot: AtomicU32,
    /// AV-01/CS-01 read/write block reason bitmap; non-zero => MISS-only.
    pub block: AtomicU32,
    /// Write-only block bitmap (AV-01 TEMP_BUCKET).
    pub write_block: AtomicU32,
    pub frontier: FrontierState,
    pub boot_id: String,
    pub draining: AtomicBool,
    /// CS-08 drain flush window: writes continue until this monotonic ms.
    pub drain_flush_until_ms: AtomicU64,
    /// True when the current drain asked to cancel queued work (after flush).
    pub drain_cancel_queued: AtomicBool,
    pub nh_dirty: AtomicBool,
    pub slot_region: RwLock<Option<Arc<SlotRegion>>>,
    pub queue: Mutex<QueueState>,
    pub completions: Mutex<VecDeque<CompletionData>>,
    pub rdma: RwLock<Option<Arc<dyn rdma::RdmaTransport>>>,
    pub rdma_releases: Mutex<VecDeque<rdma::RdmaRelease>>,
    pub next_release_token: AtomicU64,
    pub prefetch: Mutex<PrefetchCache>,
    pub rdma_degrade: Mutex<RdmaDegradeState>,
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
    pub notify_publish: tokio::sync::Notify,
    pub notify_heartbeat: tokio::sync::Notify,
    pub publish_mu: tokio::sync::Mutex<()>,
    pub get_sem: tokio::sync::Semaphore,
    pub put_gate: PermitGate,
    pub feat: Feat,
    pub exec: Arc<ReadExec>,
    /// DP-07/DP-11 heartbeat and timeline state.
    pub hb_seq: AtomicU64,
    pub timeline: AtomicU64,
    pub fork_seq: AtomicU64,
    pub durable_seq: AtomicU64,
    /// Recent published objects for replay on timeline/fork switch (≤4096).
    pub published_ring: Mutex<kvcat_client::ReplayRing>,
    /// First submission time of a pending start-read permit request (50 ms
    /// fallback) and last heartbeat permit application timestamp.
    pub read_pending_since_ms: AtomicU64,
    pub last_permit_ms: AtomicU64,
    pub last_hb_ok_ms: AtomicU64,
    /// Set on heartbeat failure, cleared on the next successful heartbeat.
    /// Gates the DP-07 50 ms fallback so an outage keeps the degraded clamp.
    pub catalog_unreachable: AtomicBool,
    pub resync_requested: AtomicBool,
    pub write_ok_at_ms: Arc<AtomicU64>,
    pub last_put_cut_ms: AtomicU64,
    /// True once a store job enqueues publishes row-by-row; flush then caps
    /// each request at 32 rows (DP-11) while legacy bulk enqueues keep the
    /// 500-row compatibility batch.
    pub publish_row_mode: AtomicBool,
    pub loop_stop: Arc<AtomicBool>,
    pub prefault_stop: Arc<AtomicBool>,
    pub prefault_stats: Arc<slots::PrefaultStats>,
    pub prefault_handle: Mutex<Option<std::thread::JoinHandle<()>>>,
}

static ENGINE_REGISTRY: OnceLock<Mutex<Vec<Weak<EngineInner>>>> = OnceLock::new();
thread_local! {
    static IN_POISON_HOOK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Engine currently executing on this thread (set by FFI guard closures).
    /// Scopes poison-recovery failure to the engine that actually hit the
    /// poisoned lock; unset on background loop threads keeps fail-all.
    static CURRENT_ENGINE: std::cell::Cell<Option<*const EngineInner>> =
        const { std::cell::Cell::new(None) };
}

struct CurrentEngineGuard {
    prev: Option<*const EngineInner>,
}
impl Drop for CurrentEngineGuard {
    fn drop(&mut self) {
        CURRENT_ENGINE.with(|c| c.set(self.prev));
    }
}

fn enter_current_engine(p: *const EngineInner) -> CurrentEngineGuard {
    let prev = CURRENT_ENGINE.with(|c| c.replace(Some(p)));
    CurrentEngineGuard { prev }
}

fn engine_registry() -> &'static Mutex<Vec<Weak<EngineInner>>> {
    ENGINE_REGISTRY.get_or_init(|| Mutex::new(Vec::new()))
}

fn poison_hook() {
    if IN_POISON_HOOK.with(|c| c.replace(true)) {
        return;
    }
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            IN_POISON_HOOK.with(|c| c.set(false));
        }
    }
    let _r = Reset;
    let target = CURRENT_ENGINE.with(|c| c.get());
    let engines: Vec<Arc<EngineInner>> = engine_registry()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter_map(|w| w.upgrade())
        .collect();
    for e in engines {
        if target.is_none() || target == Some(Arc::as_ptr(&e)) {
            e.fail("poison", "poisoned lock recovered");
        }
    }
}

fn register_engine(inner: &Arc<EngineInner>) {
    engine_registry()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push(Arc::downgrade(inner));
    kvs3_sync::lock::set_poison_hook(poison_hook);
}

impl EngineInner {
    /// DP-07 start-read 50 ms fallback predicate. Disabled while the catalog
    /// is unreachable so the 5 s degraded clamp persists through an outage.
    pub(crate) fn start_read_fallback_due(&self, now_ms: u64) -> bool {
        if self.catalog_unreachable.load(Ordering::Acquire) {
            return false;
        }
        let pend = self.read_pending_since_ms.load(Ordering::Acquire);
        pend != 0
            && now_ms.saturating_sub(pend) >= 50
            && self.last_permit_ms.load(Ordering::Acquire) < pend
    }

    /// True when an active PUT job must stop/cancel because of drain. During
    /// a CS-08 flush window (drain cancel_queued with flush_ms > 0) writes
    /// continue until the deadline so buffered rows can be uploaded/published.
    pub(crate) fn write_cancel_requested(&self) -> bool {
        if !self.draining.load(Ordering::Relaxed) {
            return false;
        }
        if !self.drain_cancel_queued.load(Ordering::Relaxed) {
            return false;
        }
        let until = self.drain_flush_until_ms.load(Ordering::Relaxed);
        if until != 0 && mono_now_ms() < until {
            return false;
        }
        true
    }

    pub(crate) fn open_work_reset(&self) {
        self.exec.reset_state();
        self.queue
            .lock()
            .unwrap_or_else(|p| {
                kvs3_sync::lock::note_poison();
                p.into_inner()
            })
            .active_jobs = 0;
    }

    pub(crate) fn now_ms(&self) -> u64 {
        mono_now_ms()
    }

    pub(crate) fn note_panic(&self, component: &'static str) {
        kvs3_common::supervise::note_panic(component);
    }

    /// Enter the irreversible FAILED state (AV-06): stop accepting work, end
    /// live v2 jobs, refresh hot bits and report ready=false until restart.
    pub(crate) fn fail(self: &Arc<Self>, reason: &'static str, msg: &str) {
        let already = self.exec.bit_set(read_exec::EXEC_FAILED);
        if !already {
            self.note_panic("ffi");
            self.metrics.config_error();
            logging::log_event("engine_failed", "error", reason, "", "", "", msg);
        }
        self.ready.store(false, Ordering::Release);
        // Poison recovery can run while the poisoned lock's guard is still
        // held by the PoisonError value; taking engine locks (including
        // exec.set_bit, which locks core) or ending jobs here would
        // self-deadlock. Set the lock-free failed bits and defer locking work
        // to callers (all hot paths now observe FAILED).
        if IN_POISON_HOOK.with(|c| c.get()) {
            self.exec.mark_failed_poison();
            let h = self.hot.load(Ordering::Acquire);
            self.hot.store(
                (h & !HOT_READY) | HOT_FAILED | HOT_MISS_ONLY,
                Ordering::Release,
            );
            return;
        }
        self.exec.set_bit(read_exec::EXEC_FAILED);
        self.exec.end_all(self, read_exec::End::Unhealthy, true);
        self.refresh_hot();
    }

    /// Admission probe flags: bit0 readable, bit2 offer expired, bit3 cap
    /// exploration, bit4 draining.
    pub(crate) fn ready_flags(&self) -> u32 {
        let mut fl = 0u32;
        if self.is_read_ready() {
            fl |= 1;
        }
        const OFFER_TTL_MS: u64 = 5000;
        let (expired, exploring) = {
            let b = self.budget.lock().unwrap_or_else(|p| {
                kvs3_sync::lock::note_poison();
                p.into_inner()
            });
            let now = mono_now_ms();
            let expired = b.offer_at_ms != 0 && now.saturating_sub(b.offer_at_ms) > OFFER_TTL_MS;
            let exploring = b.bw.current_cap() < b.link_bytes_per_s * 0.999;
            (expired, exploring)
        };
        if expired {
            fl |= 4;
        }
        if exploring {
            fl |= 8;
        }
        if self.draining.load(Ordering::Relaxed) {
            fl |= 16;
        }
        fl
    }

    /// (b_admit bytes/s, flags bits 2/3/4).
    pub(crate) fn admit_rate(&self, now: u64) -> (f64, u32) {
        let mut b = self.budget.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        let rate = b.admit_rate(now, self.feat.admission_v2);
        let mut f = 0u32;
        if b.offer_at_ms != 0 && now.saturating_sub(b.offer_at_ms) > 5000 {
            f |= 4;
        }
        if b.bw.current_cap() < b.link_bytes_per_s * 0.999 {
            f |= 8;
        }
        if self.draining.load(Ordering::Relaxed) {
            f |= 16;
        }
        (rate, f)
    }

    /// Bucket selected for PUTs under the resolved key durability class.
    pub(crate) fn put_bucket_for(&self, durability: &str) -> &str {
        if durability == "temp" {
            if let Some(b) = self.cfg.write_policy.temp_bucket.as_deref() {
                return b;
            }
        }
        &self.cfg.bucket
    }

    /// Optional fallback bucket for GET misses on the main bucket. Only used
    /// when configured and distinct from the main bucket.
    pub(crate) fn get_temp_bucket(&self) -> Option<&str> {
        let b = self.cfg.write_policy.temp_bucket.as_deref()?;
        if b.is_empty() || b == self.cfg.bucket {
            None
        } else {
            Some(b)
        }
    }

    /// Record publish acknowledgement and keep the bounded replay ring.
    pub(crate) fn record_publish_ack(
        &self,
        ns: &str,
        objs: &[ObjMeta],
        ack: &crate::kvcat_client::PublishAck,
    ) {
        self.published_ring
            .lock()
            .unwrap_or_else(|p| {
                kvs3_sync::lock::note_poison();
                p.into_inner()
            })
            .on_ack(ns, ack.timeline, ack.seq, objs);
        if ack.timeline != 0 {
            let old = self.timeline.load(Ordering::Acquire);
            if old == 0 {
                self.timeline.store(ack.timeline, Ordering::Release);
            }
        }
        self.prune_published();
    }

    pub(crate) fn prune_published(&self) {
        let durable = self.durable_seq.load(Ordering::Acquire);
        if durable == 0 {
            return;
        }
        let ns = self.current_ns_id();
        let tl = self.timeline.load(Ordering::Acquire);
        self.published_ring
            .lock()
            .unwrap_or_else(|p| {
                kvs3_sync::lock::note_poison();
                p.into_inner()
            })
            .on_durable(&ns, tl, durable);
    }

    /// 410 without a known fork boundary: replay every entry for this ns.
    pub(crate) fn replay_all_published(&self) {
        let ns = self.current_ns_id();
        let objs = self
            .published_ring
            .lock()
            .unwrap_or_else(|p| {
                kvs3_sync::lock::note_poison();
                p.into_inner()
            })
            .take_all(&ns);
        if !objs.is_empty() {
            self.metrics
                .publish_replayed
                .fetch_add(objs.len() as u64, Ordering::Relaxed);
            self.enqueue_publishes(&ns, objs);
        }
    }

    /// CP-06/AV-07 timeline/fork/durable handling from heartbeat/publish.
    pub(crate) fn handle_timeline(&self, timeline: u64, fork_seq: u64, durable_seq: u64) {
        if durable_seq > 0 {
            self.durable_seq.fetch_max(durable_seq, Ordering::AcqRel);
        }
        if timeline != 0 {
            let old = self.timeline.swap(timeline, Ordering::AcqRel);
            self.fork_seq.store(fork_seq, Ordering::Release);
            if old != 0 && old != timeline {
                let ns = self.current_ns_id();
                let objs = self
                    .published_ring
                    .lock()
                    .unwrap_or_else(|p| {
                        kvs3_sync::lock::note_poison();
                        p.into_inner()
                    })
                    .on_timeline(&ns, timeline, fork_seq);
                if !objs.is_empty() {
                    self.metrics
                        .publish_replayed
                        .fetch_add(objs.len() as u64, Ordering::Relaxed);
                    self.enqueue_publishes(&ns, objs);
                }
                let applied = self
                    .control
                    .lock()
                    .unwrap_or_else(|p| {
                        kvs3_sync::lock::note_poison();
                        p.into_inner()
                    })
                    .seq;
                if applied > fork_seq {
                    self.resync_requested.store(true, Ordering::Release);
                }
            }
        } else if fork_seq != 0 {
            self.fork_seq.store(fork_seq, Ordering::Release);
        }
        self.prune_published();
    }

    /// AV-11 PUT congestion window: 503/429 shrinks the effective PUT permit
    /// limit by 30% (at most once per 200 ms), never below 2.
    pub(crate) fn note_put_congestion(&self) {
        let now = mono_now_ms();
        let last = self.last_put_cut_ms.load(Ordering::Acquire);
        if now.saturating_sub(last) < 200 {
            return;
        }
        if self
            .last_put_cut_ms
            .compare_exchange(last, now, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let local = self.cfg.io.max_inflight_puts.max(1) as u32;
        let cur = self.put_gate.limit().min(local);
        let next = ((cur as f64 * 0.7).floor() as u32).max(2.min(local));
        self.put_gate.set_limit(next);
    }

    pub(crate) fn current_ns_id(&self) -> String {
        // Always the namespace actually in use (also while fenced: the last
        // committed ns, never a placeholder) — R2-17.
        self.ns
            .read()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .ns_id
            .clone()
    }

    /// One control-lock acquisition for the GET hot path: return the live S3
    /// store and the pre-derived MAC key together instead of locking twice.
    pub(crate) fn get_s3_and_mac_key(&self) -> Result<(Arc<S3Store>, Option<[u8; 32]>), String> {
        let ctrl = self.control.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        match ctrl.s3.clone() {
            Some(s3) => Ok((s3, ctrl.mac_key_derived)),
            None => Err("s3 not initialized".into()),
        }
    }

    pub(crate) fn current_generation(&self) -> String {
        self.control
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .local_generation
            .clone()
    }

    pub(crate) fn apply_snapshot(&self, snap: &Snapshot) {
        let filter = snap
            .filter
            .as_ref()
            .and_then(|s| Fuse16::from_snapshot(s).ok())
            .map(Filter::Fuse16);
        let mut p = self.presence.write().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        p.apply_snapshot_filter(snap.seq, filter, snap.keys);
        // Applied sequence advances under the same presence write lock so a
        // concurrent delta token check observes the snapshot atomically.
        self.control
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .seq = snap.seq;
        drop(p);
    }

    pub(crate) fn apply_decoded_snapshot(&self, snap: DecodedSnapshot) -> Result<(), String> {
        let seq = snap.seq;
        let keys = snap.keys;
        // Consume the decoded snapshot and move the fingerprint buffer into
        // the Fuse16 filter instead of cloning a multi-MB buffer.
        let filter = snap.into_filter()?;
        let mut p = self.presence.write().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        p.apply_snapshot_filter(seq, filter, keys);
        self.control
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .seq = seq;
        drop(p);
        Ok(())
    }

    pub(crate) fn push_completion(&self, c: CompletionData) {
        if c.kind == JobKind::Load {
            self.metrics.note_load_outcome(c.outcome.as_str());
        }
        self.completions
            .lock()
            .unwrap_or_else(|p| {
                kvs3_sync::lock::note_poison();
                p.into_inner()
            })
            .push_back(c);
        self.notify_dispatcher.notify_one();
    }

    /// Set or clear one reason bit; returns true iff availability changed
    /// (old == 0) != (new == 0) for a single log at the caller (CS-01).
    pub(crate) fn set_block_bit(&self, bit: u32, on: bool) -> bool {
        if on {
            self.apply_block_bits(bit, 0)
        } else {
            self.apply_block_bits(0, bit)
        }
    }

    /// Atomically update read block reason bits and HOT_MISS_ONLY under the
    /// availability lock (DP-15; avoids interleaving block != 0 with hot ready).
    pub(crate) fn apply_block_bits(&self, set: u32, clear: u32) -> bool {
        let _g = self.avail_lock.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        let old = self.block.load(Ordering::Acquire);
        let new = (old | set) & !clear;
        self.block.store(new, Ordering::Release);
        if new == 0 {
            self.hot.fetch_and(!HOT_MISS_ONLY, Ordering::AcqRel);
        } else {
            self.hot.fetch_or(HOT_MISS_ONLY, Ordering::AcqRel);
        }
        (old == 0) != (new == 0)
    }

    /// Atomically update write-only block bits and HOT_WRITE_BLOCKED.
    pub(crate) fn set_write_block_bit(&self, bit: u32, on: bool) -> bool {
        let _g = self.avail_lock.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        let old = self.write_block.load(Ordering::Acquire);
        let new = if on { old | bit } else { old & !bit };
        self.write_block.store(new, Ordering::Release);
        if new == 0 {
            self.hot.fetch_and(!HOT_WRITE_BLOCKED, Ordering::AcqRel);
        } else {
            self.hot.fetch_or(HOT_WRITE_BLOCKED, Ordering::AcqRel);
        }
        (old == 0) != (new == 0)
    }

    /// Record one EN-14 histogram sample by fixed sample id.
    pub(crate) fn push_sample(&self, sid: usize, secs: f64) {
        if secs.is_finite() && secs >= 0.0 {
            self.sample_rings.push(sid, secs as f32);
        }
    }

    pub(crate) fn note_frontier_raw(&self, key: &[u8], req_tag: &str) -> u32 {
        let Some(raw) = frontier::raw36(key) else {
            return 0;
        };
        self.frontier.note(&raw, req_tag, &self.metrics) as u32
    }

    pub(crate) fn set_rdma_transport(&self, t: Arc<dyn rdma::RdmaTransport>) {
        *self.rdma.write().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        }) = Some(t);
        self.metrics.set_rdma_enabled(true);
    }

    /// Whether the resolved transport mode permits RDMA GET (get/rdma).
    pub(crate) fn rdma_get_enabled(&self) -> bool {
        matches!(
            self.cfg.rdma.resolved_mode,
            crate::config::TransportMode::Get | crate::config::TransportMode::Rdma
        )
    }

    /// W12 adaptive fallback is active only when enabled and threshold > 0.
    pub(crate) fn rdma_adaptive_enabled(&self) -> bool {
        self.cfg.rdma.adaptive_fallback && self.cfg.rdma.decline_threshold > 0
    }

    /// True while RDMA is actively degraded and must be skipped for HTTP.
    /// Once the cooldown elapses this returns false (half-open) so the first
    /// RDMA request acts as a probe; a probe success clears degradation and a
    /// probe failure re-enters a fresh cooldown.
    pub(crate) fn rdma_degraded(&self) -> bool {
        if !self.rdma_adaptive_enabled() {
            return false;
        }
        let st = self.rdma_degrade.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        st.degraded && mono_now_ms() < st.degraded_until_ms
    }

    /// Record one actual RDMA attempt failure (decline, HTTP fallback,
    /// uncertain outcome, or local header-generation failure). Plain HTTP
    /// activity never calls this.
    pub(crate) fn note_rdma_failure(&self) {
        if !self.rdma_adaptive_enabled() {
            return;
        }
        let now = mono_now_ms();
        let cooldown_ms = self.cfg.rdma.fallback_cooldown_ms;
        let threshold = self.cfg.rdma.decline_threshold;
        let mut st = self.rdma_degrade.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        if st.degraded {
            if now >= st.degraded_until_ms {
                // Half-open probe failed: re-enter a fresh cooldown.
                st.degraded_until_ms = now.saturating_add(cooldown_ms);
                st.consecutive_failures = 0;
            }
            return;
        }
        st.consecutive_failures = st.consecutive_failures.saturating_add(1);
        if st.consecutive_failures >= threshold {
            st.degraded = true;
            st.degraded_until_ms = now.saturating_add(cooldown_ms);
            st.consecutive_failures = 0;
            self.metrics.set_rdma_degraded(true);
            crate::logging::log_raw(format!(
                "kvs3-engine: RDMA adaptive fallback degraded after {threshold} consecutive failures for {cooldown_ms}ms; using HTTP"
            ));
        }
    }

    /// Record one successful actual RDMA attempt (native GET transfer or
    /// multipart RDMA PUT success). Clears degradation and resets the
    /// consecutive failure counter.
    pub(crate) fn note_rdma_success(&self) {
        let mut st = self.rdma_degrade.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        st.consecutive_failures = 0;
        if st.degraded {
            st.degraded = false;
            st.degraded_until_ms = 0;
            self.metrics.set_rdma_degraded(false);
            crate::logging::log_raw(
                "kvs3-engine: RDMA adaptive fallback recovered; RDMA re-enabled".to_string(),
            );
        }
    }

    /// Whether the resolved transport mode permits safe multipart RDMA PUT
    /// (rdma only; mode=get keeps PUT on HTTP). Degraded RDMA routes PUTs to
    /// plain HTTP.
    pub(crate) fn rdma_put_enabled(&self) -> bool {
        self.cfg.rdma.resolved_mode == crate::config::TransportMode::Rdma && !self.rdma_degraded()
    }

    /// Return the RDMA transport only when the effective mode enables RDMA GET
    /// and adaptive fallback is not currently degraded.
    pub(crate) fn get_rdma_transport(&self) -> Option<Arc<dyn rdma::RdmaTransport>> {
        if self.rdma_get_enabled() && !self.rdma_degraded() {
            self.rdma
                .read()
                .unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                })
                .clone()
        } else {
            None
        }
    }

    pub(crate) fn clear_rdma_transport(&self) {
        *self.rdma.write().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        }) = None;
        self.metrics.set_rdma_enabled(false);
    }

    /// Clear all prefetch entries and bump the cache epoch so in-flight tasks
    /// discard their results. Called on ns switch, drain and close.
    pub(crate) fn clear_prefetch_cache(&self) {
        self.prefetch
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .clear();
    }

    /// Complete a prefetch task with validated row data. Returns false when
    /// the entry was cleared/evicted/expired or the namespace/generation
    /// changed; the caller accounts a prefetch drop.
    pub(crate) fn complete_prefetch(
        &self,
        key: &[u8],
        token: u64,
        epoch: u64,
        ns_id: &str,
        data: Vec<u8>,
    ) -> bool {
        let now = Instant::now();
        if self.closed.load(Ordering::Relaxed) || self.draining.load(Ordering::Relaxed) {
            return false;
        }
        let mut c = self.prefetch.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        if c.epoch != epoch {
            return false;
        }
        if c.row_bytes != data.len() {
            if let Some(e) = c.entries.get(key) {
                if e.token == token && matches!(e.state, PrefetchState::InFlight) {
                    c.entries.remove(key);
                }
            }
            return false;
        }
        let Some(e) = c.entries.get_mut(key) else {
            return false;
        };
        if e.token != token
            || e.ns_id != ns_id
            || !matches!(e.state, PrefetchState::InFlight)
            || e.expires_at <= now
        {
            let matches_token = e.token == token;
            if matches_token {
                c.entries.remove(key);
            }
            return false;
        }
        e.state = PrefetchState::Ready {
            data: Arc::new(data),
        };
        e.expires_at = now + PREFETCH_TTL;
        true
    }

    /// Remove an in-flight/ready prefetch entry after a failed task. Returns
    /// true when an entry with the same token was actually removed.
    pub(crate) fn fail_prefetch(&self, key: &[u8], token: u64, epoch: u64) -> bool {
        let mut c = self.prefetch.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        if c.epoch != epoch {
            return false;
        }
        match c.entries.get(key) {
            Some(e) if e.token == token && matches!(e.state, PrefetchState::InFlight) => {
                c.entries.remove(key);
                true
            }
            Some(e) if e.token == token => {
                c.entries.remove(key);
                true
            }
            _ => false,
        }
    }

    /// Register a deferred slot release for an uncertain RDMA GET. The token
    /// becomes visible from released_tokens() only after the transfer timeout
    /// plus release margin have elapsed.
    pub(crate) fn register_rdma_release(&self) -> u64 {
        let token = self.next_release_token.fetch_add(1, Ordering::SeqCst) + 1;
        let ready_at_ms = mono_now_ms()
            .saturating_add(self.cfg.rdma.transfer_timeout_ms)
            .saturating_add(self.cfg.rdma.release_margin_ms);
        let mut q = self.rdma_releases.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        q.push_back(rdma::RdmaRelease { token, ready_at_ms });
        self.metrics.set_rdma_pending_releases(q.len());
        token
    }

    pub(crate) fn take_ready_rdma_releases(&self) -> Vec<u64> {
        let now = mono_now_ms();
        let mut q = self.rdma_releases.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        let mut ready = Vec::new();
        let mut still_pending = VecDeque::with_capacity(q.len());
        while let Some(r) = q.pop_front() {
            if r.ready_at_ms <= now {
                ready.push(r.token);
            } else {
                still_pending.push_back(r);
            }
        }
        *q = still_pending;
        self.metrics.set_rdma_pending_releases(q.len());
        ready
    }

    /// Block (without holding the Python GIL, caller handles that) until every
    /// pending RDMA release timestamp has elapsed. Bounded by the maximum
    /// ready_at time; tokens stay queued until released_tokens() drains them.
    pub(crate) fn await_rdma_releases(&self) {
        loop {
            let wait_ms = {
                let q = self.rdma_releases.lock().unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                });
                if q.is_empty() {
                    return;
                }
                let now = mono_now_ms();
                let max_ready = q.iter().map(|r| r.ready_at_ms).max().unwrap_or(now);
                if max_ready <= now {
                    return;
                }
                max_ready - now
            };
            std::thread::sleep(Duration::from_millis(wait_ms.clamp(1, 5)));
        }
    }

    pub(crate) fn record_config_error(&self, context: &str) {
        self.metrics.config_error();
        crate::logging::log_raw(format!("kvs3-engine: FAIL_CONFIG: {context}"));
    }

    /// Queue a successful-GET access report from the raw offload key. The
    /// canonical 36-byte key is stored inline (PresKey::Raw) with no heap
    /// allocation; kid strings are produced only by the 1 Hz report loop.
    /// Overflow (and unparseable short keys) are accounted in metrics instead
    /// of being silently dropped.
    pub(crate) fn queue_access_raw(&self, key: &[u8]) {
        let Some(pk) = PresKey::from_raw_bytes(key) else {
            self.metrics.add_report_access_dropped(1);
            return;
        };
        let dropped = {
            let mut ctrl = self.control.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            if ctrl.report_buf.access.len() < REPORT_ACCESS_CAP {
                ctrl.report_buf.access.push(pk);
                false
            } else {
                true
            }
        };
        if dropped {
            self.metrics.add_report_access_dropped(1);
        }
    }

    pub(crate) fn queue_absent(&self, key: &str, reason: &str) {
        let mut ctrl = self.control.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        if ctrl.report_buf.absent.len() < REPORT_BUF_CAP {
            ctrl.report_buf.absent.push(AbsentReport {
                key: key.to_string(),
                reason: reason.to_string(),
            });
        }
    }

    pub(crate) fn queue_corrupt(&self, key: &str, reason: &str) {
        let mut ctrl = self.control.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        if ctrl.report_buf.corrupt.len() < REPORT_BUF_CAP {
            ctrl.report_buf.corrupt.push(AbsentReport {
                key: key.to_string(),
                reason: reason.to_string(),
            });
        }
    }

    pub(crate) fn mark_absent_key(&self, key: &str, reason: &str, corrupt: bool) {
        let seq = self
            .control
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .seq;
        self.presence
            .write()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .mark_absent(key, seq, mono_now_ms());
        self.metrics.absent_ops.fetch_add(1, Ordering::Relaxed);
        if corrupt {
            self.queue_corrupt(key, reason);
        } else {
            self.queue_absent(key, reason);
        }
    }

    /// Raw offload-key variant of mark_absent: marks the compact presence key
    /// directly and only formats the kid string for the report buffer.
    pub(crate) fn mark_absent_raw_key(&self, key: &[u8], reason: &str, corrupt: bool) {
        let seq = self
            .control
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .seq;
        self.presence
            .write()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .mark_absent_raw(key, seq, mono_now_ms());
        self.metrics.absent_ops.fetch_add(1, Ordering::Relaxed);
        let _ = with_key_id(key, |kid| {
            if corrupt {
                self.queue_corrupt(kid, reason);
            } else {
                self.queue_absent(kid, reason);
            }
        });
    }

    /// Per-row publish entry point (DP-11): enables the 32-row flush cap and
    /// enqueues one successfully uploaded row.
    pub(crate) fn enqueue_publish_row(&self, ns_id: &str, obj: ObjMeta) {
        self.publish_row_mode.store(true, Ordering::Relaxed);
        self.enqueue_publishes(ns_id, vec![obj]);
    }

    pub(crate) fn enqueue_publishes(&self, ns_id: &str, objs: Vec<ObjMeta>) {
        let mut drops = PublishDropInfo::default();
        {
            let mut ctrl = self.control.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            for o in objs {
                let bytes = o.len as u64;
                if !ctrl.pending_publishes.push(ns_id, o) {
                    drops.count += 1;
                    drops.bytes += bytes;
                }
            }
        }
        if drops.count > 0 {
            self.metrics.dropped_publish_queue_full(drops.count);
            crate::logging::log_raw(format!(
                "kvs3-engine: pending_publishes full, dropped {} publish(es)",
                drops.count
            ));
        }
        if drops.bytes > 0 {
            self.metrics.add_put_orphan_bytes(drops.bytes);
        }
        self.notify_publish.notify_one();
    }

    pub(crate) fn enqueue_releases(&self, ns_id: &str, keys: Vec<String>) {
        let mut ctrl = self.control.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        for k in keys {
            if ctrl.pending_releases.len() < PENDING_RELEASES_CAP {
                ctrl.pending_releases.push((ns_id.to_string(), k));
            }
        }
    }

    pub(crate) fn enqueue_frontier_count(&self, key: String, count: u32) {
        if let Some(raw) = frontier::kid_to_raw36(&key) {
            self.frontier.receipt(&raw, count, &self.metrics);
        }
    }

    pub(crate) fn read_breaker_closed(&self) -> bool {
        let now_s = mono_now_ms() as f64 / 1000.0;
        self.breaker
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .is_closed(now_s)
    }

    pub(crate) fn write_breaker_closed(&self) -> bool {
        let now_s = mono_now_ms() as f64 / 1000.0;
        self.write_breaker
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .is_closed(now_s)
    }

    /// Recompute the DP-15 readiness bitmap from the authoritative states.
    pub(crate) fn refresh_hot(&self) {
        let mut h = 0u32;
        if self.ready.load(Ordering::Relaxed) {
            h |= HOT_READY;
        }
        if self.block.load(Ordering::Relaxed) != 0 {
            h |= HOT_MISS_ONLY;
        }
        if self.write_block.load(Ordering::Relaxed) != 0 {
            h |= HOT_WRITE_BLOCKED;
        }
        {
            let ctrl = self.control.lock().unwrap_or_else(|p| {
                kvs3_sync::lock::note_poison();
                p.into_inner()
            });
            if ctrl.fenced {
                h |= HOT_FENCED;
            }
            if !ctrl.switch_read_ok {
                h |= HOT_READ_OFF_HOST;
            }
            if !ctrl.read_enabled {
                h |= HOT_READ_OFF_SRV;
            }
            if !ctrl.switch_write_ok {
                h |= HOT_WRITE_OFF_HOST;
            }
            if !ctrl.write_enabled {
                h |= HOT_WRITE_OFF_SRV;
            }
        }
        if self.closed.load(Ordering::Relaxed) {
            h |= HOT_CLOSED;
        }
        let eb = self.exec.bits.load(Ordering::Acquire);
        if eb & read_exec::EXEC_BREAKER != 0 {
            h |= HOT_READ_BREAKER;
        }
        if eb & read_exec::EXEC_EP_DOWN != 0 {
            h |= HOT_EP_DOWN;
        }
        if eb & read_exec::EXEC_CLOSED != 0 {
            h |= HOT_CLOSED;
        }
        if eb & read_exec::EXEC_FAILED != 0 {
            h |= HOT_FAILED;
        }
        let now_s = mono_now_ms() as f64 / 1000.0;
        {
            let mut br = self.breaker.lock().unwrap_or_else(|p| {
                kvs3_sync::lock::note_poison();
                p.into_inner()
            });
            if !br.is_closed(now_s) {
                h |= HOT_READ_BREAKER;
            }
        }
        {
            let mut bw = self.write_breaker.lock().unwrap_or_else(|p| {
                kvs3_sync::lock::note_poison();
                p.into_inner()
            });
            if !bw.is_closed(now_s) {
                h |= HOT_WRITE_BREAKER;
            }
        }
        {
            let _g = self.avail_lock.lock().unwrap_or_else(|p| {
                kvs3_sync::lock::note_poison();
                p.into_inner()
            });
            if self.block.load(Ordering::Acquire) != 0 {
                h |= HOT_MISS_ONLY;
            } else {
                h &= !HOT_MISS_ONLY;
            }
            if self.write_block.load(Ordering::Acquire) != 0 {
                h |= HOT_WRITE_BLOCKED;
            } else {
                h &= !HOT_WRITE_BLOCKED;
            }
            self.hot.store(h, Ordering::Release);
        }
        let now_ms = mono_now_ms();
        let ok_at = self
            .budget
            .lock()
            .unwrap_or_else(|p| {
                kvs3_sync::lock::note_poison();
                p.into_inner()
            })
            .write_ok_at(now_ms);
        self.write_ok_at_ms.store(ok_at, Ordering::Release);
    }

    fn is_read_ready_slow(&self) -> bool {
        if self.closed.load(Ordering::Relaxed)
            || !self.ready.load(Ordering::Relaxed)
            || self.block.load(Ordering::Relaxed) != 0
            || self.exec.bits.load(Ordering::Acquire)
                & (read_exec::EXEC_BREAKER
                    | read_exec::EXEC_EP_DOWN
                    | read_exec::EXEC_CLOSED
                    | read_exec::EXEC_FAILED)
                != 0
        {
            return false;
        }
        let ctrl = self.control.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        if ctrl.fenced || !ctrl.switch_read_ok || !ctrl.read_enabled {
            return false;
        }
        drop(ctrl);
        // A poisoned-lock recovery hook may have just flipped FAILED while we
        // waited for the lock; re-check before reporting ready.
        if self.closed.load(Ordering::Relaxed)
            || !self.ready.load(Ordering::Relaxed)
            || self.exec.bits.load(Ordering::Acquire)
                & (read_exec::EXEC_BREAKER
                    | read_exec::EXEC_EP_DOWN
                    | read_exec::EXEC_CLOSED
                    | read_exec::EXEC_FAILED)
                != 0
        {
            return false;
        }
        self.read_breaker_closed()
    }

    /// Advertise actual in-use permits plus the fixed local capacity to kvcat
    /// (DP-07/AV-11). Never advertise the grant-controlled gate limit as the
    /// cap: a zero grant would otherwise shrink the cap to 0 and deadlock
    /// both GET and PUT permit allocation forever.
    pub(crate) fn permit_report(&self) -> (u32, u32, u32, u32) {
        let local_get = self.cfg.io.max_inflight_reads.max(1) as u32;
        let local_put = self.cfg.io.max_inflight_puts.max(1) as u32;
        (
            self.exec.gate.in_use(),
            local_get,
            self.put_gate.in_use(),
            local_put,
        )
    }

    pub(crate) fn is_read_ready(&self) -> bool {
        if self.feat.hot_ready {
            let h = self.hot.load(Ordering::Acquire);
            return h & (HOT_READ_BLOCK | HOT_READY) == HOT_READY;
        }
        self.is_read_ready_slow()
    }

    /// Write readiness excluding token-bucket pacing (fenced, flags, closed,
    /// breaker). Used to fast-fail queued PUTs (R2-37).
    pub(crate) fn write_gate_ready(&self) -> bool {
        if self.feat.hot_ready {
            let h = self.hot.load(Ordering::Acquire);
            return h & (HOT_WRITE_BLOCK | HOT_READY) == HOT_READY;
        }
        if self.closed.load(Ordering::Relaxed)
            || !self.ready.load(Ordering::Relaxed)
            || self.block.load(Ordering::Relaxed) != 0
            || self.write_block.load(Ordering::Relaxed) != 0
            || self.exec.bits.load(Ordering::Acquire)
                & (read_exec::EXEC_EP_DOWN | read_exec::EXEC_CLOSED | read_exec::EXEC_FAILED)
                != 0
        {
            return false;
        }
        let ctrl = self.control.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        if ctrl.fenced
            || !ctrl.switch_read_ok
            || !ctrl.read_enabled
            || !ctrl.switch_write_ok
            || !ctrl.write_enabled
        {
            return false;
        }
        drop(ctrl);
        if self.closed.load(Ordering::Relaxed)
            || !self.ready.load(Ordering::Relaxed)
            || self.exec.bits.load(Ordering::Acquire)
                & (read_exec::EXEC_EP_DOWN | read_exec::EXEC_CLOSED | read_exec::EXEC_FAILED)
                != 0
        {
            return false;
        }
        self.read_breaker_closed() && self.write_breaker_closed()
    }

    pub(crate) fn is_write_ready(&self) -> bool {
        if !self.write_gate_ready() {
            return false;
        }
        let now_ms = mono_now_ms();
        if self.feat.hot_ready {
            return now_ms >= self.write_ok_at_ms.load(Ordering::Acquire);
        }
        let mut b = self.budget.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        b.write_ready(now_ms)
    }

    pub(crate) fn try_take_write_bytes(&self, bytes: u64) -> bool {
        self.budget
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .try_take_write(bytes, mono_now_ms())
    }

    pub(crate) fn stats_map(&self) -> BTreeMap<String, f64> {
        let now_ms = mono_now_ms();
        let now_s = now_ms as f64 / 1000.0;
        let mut map = BTreeMap::new();
        let (
            lag,
            fenced_ctrl,
            miss_only_flag,
            none_hash_mismatch,
            switch_pending,
            switch_attempts,
            read_enabled,
            write_enabled,
            pending_publishes_len,
            pending_releases_len,
            report_sizes,
            mac_enabled,
            block_bits,
            write_block_bits,
        ) = {
            let ctrl = self.control.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            (
                ctrl.catalog_down_start
                    .map(|t| t.elapsed().as_secs_f64())
                    .unwrap_or(0.0),
                ctrl.fenced,
                self.block.load(Ordering::Relaxed) != 0,
                ctrl.none_hash_mismatch,
                ctrl.switch_pending || ctrl.switch_in_flight,
                ctrl.switch_attempts,
                ctrl.read_enabled,
                ctrl.write_enabled,
                ctrl.pending_publishes.len(),
                ctrl.pending_releases.len(),
                (
                    ctrl.report_buf.access.len(),
                    ctrl.report_buf.absent.len(),
                    ctrl.report_buf.corrupt.len(),
                    0usize,
                ),
                ctrl.mac_key.is_some(),
                self.block.load(Ordering::Relaxed),
                self.write_block.load(Ordering::Relaxed),
            )
        };
        let frontier_len = self.frontier.len();
        let (absent, filter_keys, adds, removes, own_writes, cooldown, tentative) = {
            let p = self.presence.read().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            (
                p.absent_count(now_ms) as f64,
                p.filter_keys() as f64,
                p.add_count() as f64,
                p.remove_count() as f64,
                p.own_write_count() as f64,
                p.cooldown_count() as f64,
                p.tentative_count() as f64,
            )
        };
        let breaker_state = {
            let mut br = self.breaker.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            br.state(now_s);
            br.state_code() as f64
        };
        let breaker_write_state = {
            let mut bw = self.write_breaker.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            bw.state(now_s);
            bw.state_code() as f64
        };
        let b = self.budget.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        map.insert("filter_keys".into(), filter_keys);
        map.insert("catalog_lag_seconds".into(), lag);
        map.insert("breaker_state".into(), breaker_state);
        map.insert("breaker_write_state".into(), breaker_write_state);
        map.insert("read_share_bytes_per_s".into(), b.b_share());
        let _ = &b;
        let cap = b.bw.current_cap();
        let grant = b.grant.unwrap_or(0.0).max(0.0);
        let offer_fresh = b.offer_at_ms != 0 && now_ms.saturating_sub(b.offer_at_ms) <= 5_000;
        let offer = if offer_fresh { b.offer.max(0.0) } else { 0.0 };
        let share = b.server_share(now_ms).0;
        let target = if grant > 0.0 || offer > 0.0 {
            grant.max(offer)
        } else {
            share
        };
        map.insert("admit_bandwidth_bytes_per_s:cap".into(), cap);
        map.insert("admit_bandwidth_bytes_per_s:grant".into(), grant);
        map.insert("admit_bandwidth_bytes_per_s:offer".into(), offer);
        map.insert("admit_bandwidth_bytes_per_s:admit".into(), cap.min(target));
        map.insert(
            "read_demand_bytes_per_s".into(),
            b.read_demand_bytes_per_s(),
        );
        map.insert("queued_read_bytes".into(), b.queued_read_bytes as f64);
        map.insert("inflight_read_bytes".into(), b.inflight_read_bytes as f64);
        map.insert(
            "write_share_bytes_per_s".into(),
            b.write_grant.unwrap_or(b.write_rate),
        );
        map.insert("write_tokens".into(), b.write_tokens);
        map.insert("absent_keys".into(), absent);
        map.insert(
            "zero_copy_objects".into(),
            self.metrics.zero_copy_objects.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "zero_copy_bytes".into(),
            self.metrics.zero_copy_bytes.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "rdma_get_objects".into(),
            self.metrics.rdma_get_objects.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "rdma_get_bytes".into(),
            self.metrics.rdma_get_bytes.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "rdma_fallbacks".into(),
            self.metrics.rdma_fallbacks.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "rdma_declines".into(),
            self.metrics.rdma_declines.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "rdma_uncertain".into(),
            self.metrics.rdma_uncertain.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "rdma_pending_releases".into(),
            self.metrics.rdma_pending_releases.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "rdma_enabled".into(),
            self.metrics.rdma_enabled.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "rdma_degraded".into(),
            self.metrics.rdma_degraded.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "rdma_mode".into(),
            self.cfg.rdma.resolved_mode.code() as f64,
        );
        map.insert(
            "rdma_put_objects".into(),
            self.metrics.rdma_put_objects.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "rdma_put_bytes".into(),
            self.metrics.rdma_put_bytes.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "rdma_put_fallbacks".into(),
            self.metrics.rdma_put_fallbacks.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "rdma_put_declines".into(),
            self.metrics.rdma_put_declines.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "rdma_put_uncertain".into(),
            self.metrics.rdma_put_uncertain.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "prefetch_requests".into(),
            self.metrics.prefetch_requests.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "prefetch_hits".into(),
            self.metrics.prefetch_hits.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "prefetch_drops".into(),
            self.metrics.prefetch_drops.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "put_seg_objects".into(),
            self.metrics.put_seg_objects.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "put_seg_chunks".into(),
            self.metrics.put_seg_chunks.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "put_seg_fallbacks".into(),
            self.metrics.put_seg_fallbacks.load(Ordering::Relaxed) as f64,
        );
        let bytes_put = self.metrics.bytes_put.load(Ordering::Relaxed);
        let put_attempt_bytes = self.metrics.put_attempt_bytes.load(Ordering::Relaxed);
        map.insert(
            "put_attempts".into(),
            self.metrics.put_attempts.load(Ordering::Relaxed) as f64,
        );
        map.insert("put_attempt_bytes".into(), put_attempt_bytes as f64);
        map.insert(
            "put_orphan_bytes".into(),
            self.metrics.put_orphan_bytes.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "put_temp_objects".into(),
            self.metrics.put_temp_objects.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "put_durable_objects".into(),
            self.metrics.put_durable_objects.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "put_physical_wa".into(),
            if bytes_put == 0 {
                0.0
            } else {
                put_attempt_bytes as f64 / bytes_put.max(1) as f64
            },
        );
        map.insert(
            "get_seg_requests".into(),
            self.metrics.get_seg_requests.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "get_seg_chunks".into(),
            self.metrics.get_seg_chunks.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "get_seg_range_ignored".into(),
            self.metrics.get_seg_range_ignored.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "get_seg_map_fail".into(),
            self.metrics.get_seg_map_fail.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "fenced".into(),
            if fenced_ctrl || miss_only_flag {
                1.0
            } else {
                0.0
            },
        );
        map.insert("miss_only".into(), if miss_only_flag { 1.0 } else { 0.0 });
        map.insert(
            "none_hash_mismatch".into(),
            if none_hash_mismatch { 1.0 } else { 0.0 },
        );
        map.insert(
            "switch_pending".into(),
            if switch_pending { 1.0 } else { 0.0 },
        );
        map.insert("switch_attempts".into(), switch_attempts as f64);
        map.insert("read_enabled".into(), if read_enabled { 1.0 } else { 0.0 });
        map.insert(
            "write_enabled".into(),
            if write_enabled { 1.0 } else { 0.0 },
        );
        map.insert("mac_enabled".into(), if mac_enabled { 1.0 } else { 0.0 });
        map.insert(
            "config_error".into(),
            self.metrics.config_error_count() as f64,
        );
        map.insert(
            "dropped_publishes".into(),
            self.metrics.dropped_publishes.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "dropped_publishes_stale_ns".into(),
            self.metrics
                .dropped_publishes_stale_ns
                .load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "dropped_publishes_queue_full".into(),
            self.metrics
                .dropped_publishes_queue_full
                .load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "write_budget_denied".into(),
            self.metrics.write_budget_denied.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "write_budget_refunded_bytes".into(),
            self.metrics
                .write_budget_refunded_bytes
                .load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "write_budget_enforced".into(),
            self.metrics.write_budget_enforced.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "write_durability_temp".into(),
            self.metrics.write_durability_temp.load(Ordering::Relaxed) as f64,
        );
        map.insert("frontier_counts_len".into(), frontier_len as f64);
        map.insert("frontier_len".into(), frontier_len as f64);
        map.insert(
            "frontier_dropped".into(),
            self.metrics.frontier_dropped.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "frontier_rtt_ms".into(),
            self.metrics.frontier_rtt_us.load(Ordering::Relaxed) as f64 / 1000.0,
        );
        map.insert("block".into(), block_bits as f64);
        map.insert("write_block".into(), write_block_bits as f64);
        map.insert("pending_publishes_len".into(), pending_publishes_len as f64);
        map.insert("pending_releases_len".into(), pending_releases_len as f64);
        map.insert("report_buf_access_len".into(), report_sizes.0 as f64);
        map.insert(
            "report_access_dropped".into(),
            self.metrics.report_access_dropped.load(Ordering::Relaxed) as f64,
        );
        map.insert("report_buf_absent_len".into(), report_sizes.1 as f64);
        map.insert("report_buf_corrupt_len".into(), report_sizes.2 as f64);
        map.insert("report_buf_frontier_len".into(), report_sizes.3 as f64);
        map.insert("adds_keys".into(), adds);
        map.insert("removes_keys".into(), removes);
        map.insert("presence_adds_len".into(), adds);
        map.insert("presence_removes_len".into(), removes);
        map.insert("own_writes_keys".into(), own_writes);
        map.insert("key_cooldown".into(), cooldown);
        map.insert("presence_tentative_len".into(), tentative);
        map.insert(
            "numa_bind_failures".into(),
            numa::NUMA_BIND_FAILURES.load(Ordering::Relaxed) as f64,
        );
        for (reason, count) in self.metrics.verify_fail_snapshot() {
            map.insert(format!("verify_fail:{reason}"), count as f64);
        }
        map.insert(
            "slot_conflict".into(),
            self.exec.slot_conflict.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "retry_denied".into(),
            self.exec.retry_denied.load(Ordering::Relaxed) as f64,
        );
        let eps = self.exec.endpoints();
        map.insert("would_eject".into(), eps.would_eject() as f64);
        map.insert("probe_total".into(), eps.probe_total() as f64);
        map.insert("congested_total".into(), eps.congested_total() as f64);
        map.insert(
            "poisoned_total".into(),
            kvs3_sync::lock::POISONED_TOTAL.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "panics_total".into(),
            kvs3_common::supervise::panic_total() as f64,
        );
        map.insert("read_permits_in_use".into(), self.exec.gate.in_use() as f64);
        map.insert("read_permits_cwnd".into(), self.exec.gate.limit() as f64);
        map.insert(
            "read_permits:granted".into(),
            self.exec.fleet_limit() as f64,
        );
        map.insert("read_permits:in_use".into(), self.exec.gate.in_use() as f64);
        map.insert("read_permits:cwnd".into(), self.exec.gate.limit() as f64);
        map.insert("publish_queue_len".into(), pending_publishes_len as f64);
        map.insert(
            "control_lock_hot".into(),
            self.metrics.control_lock_hot.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "claim_retries".into(),
            self.metrics.claim_retries.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "put_rate_bytes_per_s".into(),
            self.metrics.put_rate_bytes_per_s.load(Ordering::Relaxed) as f64,
        );
        for (reason, count) in self
            .exec
            .get_retries_total
            .lock()
            .unwrap_or_else(|p| {
                kvs3_sync::lock::note_poison();
                p.into_inner()
            })
            .iter()
        {
            map.insert(format!("get_retries_total:{reason}"), *count as f64);
        }
        for (i, st) in eps.states().iter().enumerate() {
            let ep = eps.authority(i);
            map.insert(format!("endpoint_state:{ep}"), *st as u8 as f64);
        }
        map.insert(
            "prefault_blocks_done".into(),
            self.prefault_stats.done.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "prefault_blocks".into(),
            self.prefault_stats.total.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "prefault_failed".into(),
            self.prefault_stats.failed.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "prefault_forced".into(),
            self.prefault_stats.forced.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "publish_replayed_total".into(),
            self.metrics.publish_replayed.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "presence_hold_us_max".into(),
            self.metrics.presence_hold_us_max.load(Ordering::Relaxed) as f64,
        );
        map.insert(
            "log_dropped_total".into(),
            logging::log_dropped_total() as f64,
        );
        map.insert(
            "catalog_timeline".into(),
            self.timeline.load(Ordering::Relaxed) as f64,
        );
        for (outcome, count) in self.metrics.load_outcome_snapshot() {
            map.insert(format!("load_outcome_total:{outcome}"), count as f64);
        }
        for (result, count) in self.metrics.write_rows_snapshot() {
            map.insert(format!("write_rows_total:{result}"), count as f64);
        }
        for (reason, count) in self.metrics.register_rejected_snapshot() {
            map.insert(format!("register_rejected_total:{reason}"), count as f64);
        }
        map.insert(
            "ready".into(),
            if self.ready.load(Ordering::Relaxed) {
                1.0
            } else {
                0.0
            },
        );
        map
    }
}

/// Per-boot random 16 hex chars sent with register (AV-01).
fn random_boot_id() -> String {
    let mut b = [0u8; 8];
    // SAFETY: b is a valid writable buffer of the requested length.
    let n = unsafe { libc::getrandom(b.as_mut_ptr() as *mut libc::c_void, b.len(), 0) };
    if n != b.len() as isize {
        let t = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        b = t.to_le_bytes();
        b[0] ^= std::process::id() as u8;
    }
    hex::encode(b)
}

fn get_s3(inner: &Arc<EngineInner>) -> Result<Arc<S3Store>, String> {
    if let Some(s3) = inner
        .control
        .lock()
        .unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        })
        .s3
        .clone()
    {
        return Ok(s3);
    }
    Err("s3 not initialized".into())
}

fn get_kvcat(inner: &Arc<EngineInner>) -> Result<Arc<KvcatClient>, String> {
    if let Some(k) = inner
        .control
        .lock()
        .unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        })
        .kvcat
        .clone()
    {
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

fn credentials_file_mtime(cfg: &EngineConfig) -> Option<SystemTime> {
    let path = cfg.credentials_file.as_deref()?;
    std::fs::metadata(path).ok()?.modified().ok()
}

pub(crate) fn s3_http_config(cfg: &EngineConfig) -> HttpConfig {
    let conns = cfg.io.connections.max(1);
    let min_needed = (cfg.io.max_inflight_reads.max(1) + cfg.io.max_inflight_puts.max(1)).max(1);
    let pool = conns.max(min_needed);
    let get_ms = cfg.io.get_timeout_ms.max(100);
    let put_ms = cfg.io.put_timeout_ms.max(100);
    let feat = Feat::resolve(&cfg.features, cfg);
    let connect_ms = if feat.endpoint_on || feat.endpoint_observe {
        300
    } else {
        get_ms.min(3000)
    };
    HttpConfig {
        connect_timeout: Duration::from_millis(connect_ms),
        read_timeout: Duration::from_millis(get_ms),
        write_timeout: Duration::from_millis(put_ms),
        total_timeout: None,
        max_idle_per_host: pool,
        max_hosts: pool,
        keepalive: true,
        ..Default::default()
    }
}

/// Install the S3Store's shared DP-06 EndpointSet (with signed S3Prober and
/// the engine event hook; pool-clear callbacks run outside EndpointSet locks)
/// and adopt it as the read executor's endpoint set. When the store already
/// has a set installed, just adopt it.
pub(crate) fn attach_engine_endpoints(inner: &Arc<EngineInner>, s3: &Arc<S3Store>) {
    if let Some(set) = s3.endpoint_set() {
        inner.exec.adopt_endpoints(set);
        return;
    }
    let feat = Feat::resolve(&inner.cfg.features, &inner.cfg);
    if feat.endpoint_on || feat.endpoint_observe {
        s3.set_probe_target(
            &inner.cfg.bucket,
            format!("kv/_kvs3_probe/{}", inst16(&inner.cfg.instance_id)),
        );
        s3.install_endpoint_health_with(
            if feat.endpoint_on {
                kvs3_common::s3::endpoints::Mode::On
            } else {
                kvs3_common::s3::endpoints::Mode::Observe
            },
            true,
            Some(inner.exec.event_hook()),
        );
        if let Some(set) = s3.endpoint_set() {
            inner.exec.adopt_endpoints(set);
        }
    }
}

fn build_s3(inner: &Arc<EngineInner>) -> Result<Arc<S3Store>, String> {
    let cfg = &inner.cfg;
    let creds = load_credentials(cfg)?;
    let hc = s3_http_config(cfg);
    let s3 = Arc::new(S3Store::with_http_config(
        cfg.endpoints.clone(),
        &cfg.bucket,
        &cfg.region,
        creds,
        hc,
    ));
    attach_engine_endpoints(inner, &s3);
    Ok(s3)
}

/// Reload credentials from credentials_file/env. Single-flight with a >=5 s
/// cooldown (DP-06 §7 / E7): concurrent 401/403 callers coalesce on one file
/// read and the existing S3Store is rotated in place so the HTTP pool and
/// endpoint ejection state are preserved. Only a missing store builds one.
pub(crate) fn refresh_s3_credentials(inner: &Arc<EngineInner>) -> Result<Arc<S3Store>, String> {
    let mut refresh = inner.creds_refresh.lock().unwrap_or_else(|e| {
        kvs3_sync::lock::note_poison();
        e.into_inner()
    });
    let now = mono_now_ms();
    if let Ok(existing) = get_s3(inner) {
        if let Some(last_ms) = refresh.last_ms {
            if now.saturating_sub(last_ms) < 5_000 {
                return Ok(existing);
            }
        }
        let creds = load_credentials(&inner.cfg)?;
        existing.set_credentials(creds);
        let stamp = credentials_file_mtime(&inner.cfg);
        {
            let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            ctrl.creds_mtime = stamp;
            ctrl.creds_mtime_set = true;
        }
        refresh.last_ms = Some(now);
        return Ok(existing);
    }
    let fresh = build_s3(inner)?;
    let stamp = credentials_file_mtime(&inner.cfg);
    {
        let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        ctrl.s3 = Some(fresh.clone());
        ctrl.creds_mtime = stamp;
        ctrl.creds_mtime_set = true;
    }
    inner.exec.adopt_endpoints(
        fresh
            .endpoint_set()
            .unwrap_or_else(|| inner.exec.endpoints()),
    );
    refresh.last_ms = Some(now);
    Ok(fresh)
}

async fn fetch_snapshot(
    inner: &Arc<EngineInner>,
    kvcat: &Arc<KvcatClient>,
    s3: &Arc<S3Store>,
    ns_id: &str,
    allow_s3_fallback: bool,
) -> Result<DecodedSnapshot, String> {
    let want_bf16 = inner.bf16_negotiated();
    match kvcat.snapshot_filter(ns_id, want_bf16).await {
        Ok(s) => {
            if s.ns != ns_id {
                crate::logging::log_raw(format!(
                    "kvs3-engine: kvcat snapshot ns mismatch: want {ns_id}, got {}",
                    s.ns
                ));
            } else {
                return Ok(s);
            }
        }
        Err(e) => {
            if !allow_s3_fallback {
                return Err(format!("kvcat snapshot unavailable: {e}"));
            }
        }
    }
    if !allow_s3_fallback {
        return Err("kvcat snapshot unavailable".to_string());
    }
    let timeout_ms = inner.cfg.io.get_timeout_ms.clamp(100, 5000);
    let keys = [
        format!("kvcat-meta/{}/{ns_id}/snap-latest", inner.cfg.bucket),
        format!("kvcat-meta/{ns_id}/snap-latest"),
    ];
    let mut last_err = String::from("snapshot unavailable");
    for key in keys {
        let r = match tokio::time::timeout(
            Duration::from_millis(timeout_ms),
            s3.get(&inner.cfg.catalog_meta_bucket, &key),
        )
        .await
        {
            Err(_) => {
                last_err = format!("s3 snapshot timeout for {key}");
                continue;
            }
            Ok(Err(e)) => {
                last_err = format!("s3 snapshot error for {key}: {e}");
                continue;
            }
            Ok(Ok(r)) => r,
        };
        if r.status == 404 {
            last_err = format!("s3 snapshot not found at {key}");
            continue;
        }
        if r.status != 200 {
            last_err = format!("snapshot unavailable (s3 status {} at {key})", r.status);
            continue;
        }
        match kvs3_common::snapfmt::decode_snapshot_bytes(&r.body) {
            Ok(s) => {
                if s.ns != ns_id {
                    last_err = format!(
                        "s3 snapshot ns mismatch at {key}: want {ns_id}, got {}",
                        s.ns
                    );
                    continue;
                }
                return Ok(s);
            }
            Err(e) => {
                last_err = format!("s3 snapshot decode failed at {key}: {e}");
                continue;
            }
        }
    }
    Err(last_err)
}

fn load_catalog_token(cfg: &EngineConfig) -> Result<Option<String>, String> {
    let Some(path) = &cfg.catalog_token_file else {
        return Ok(None);
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let st = std::fs::metadata(path).map_err(|e| format!("catalog_token_file: {e}"))?;
        if !st.is_file() {
            return Err("catalog_token_file must be a regular file".into());
        }
        if st.permissions().mode() & 0o777 != 0o600 {
            return Err("catalog_token_file permissions must be 0600".into());
        }
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("catalog_token_file: {e}"))?;
    let tok = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .to_string();
    if tok.is_empty() {
        return Err("catalog_token_file is empty".into());
    }
    Ok(Some(tok))
}

fn load_mac_key(cfg: &EngineConfig) -> Result<Option<Vec<u8>>, String> {
    if let Some(path) = &cfg.mac_key_file {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let st = std::fs::metadata(path).map_err(|e| format!("mac_key_file: {e}"))?;
            if !st.is_file() {
                return Err("mac_key_file must be a regular file".into());
            }
            if st.permissions().mode() & 0o777 != 0o600 {
                return Err("mac_key_file permissions must be 0600".into());
            }
        }
        let text = std::fs::read_to_string(path).map_err(|e| format!("mac_key_file: {e}"))?;
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err("mac_key_file is empty".into());
        }
        return Ok(Some(trimmed.as_bytes().to_vec()));
    }
    Ok(std::env::var("KVS3_MAC_KEY")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|s| s.into_bytes()))
}

fn weights_version_path(inner: &EngineInner) -> Option<String> {
    inner
        .cfg
        .namespace
        .weights_version_file
        .clone()
        .or_else(|| {
            inner
                .ns
                .read()
                .unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                })
                .weights_version_file()
                .map(|s| s.to_string())
        })
}

fn read_weights_version(path: &str) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn weights_version_confirmed(
    configured: bool,
    server_wv: Option<&str>,
    file_version: Option<&str>,
    target_epoch: u64,
    target_gen: &str,
) -> bool {
    if !configured {
        // Test/heuristic mode without a version file: drain observation is the
        // confirmation.
        return true;
    }
    let Some(v) = file_version else {
        return false;
    };
    if let Some(swv) = server_wv {
        return !swv.is_empty() && v == swv;
    }
    v == target_epoch.to_string()
        || v == format!("fenced:{target_epoch}")
        || v == format!("fenced:{target_epoch}:{target_gen}")
        || v == format!("{target_epoch}:{target_gen}")
}

/// CS-05 state machine is active for fenced engines with a version file.
pub(crate) fn cs05_active(inner: &EngineInner) -> bool {
    inner.cfg.namespace.weights_epoch.starts_with("fenced") && weights_version_path(inner).is_some()
}

fn update_weights_file_locked(
    ctrl: &mut ControlState,
    parsed: &fence::ParsedVersionFile,
    sig: Option<&[u8]>,
) {
    let raw = parsed.raw.as_str();
    let differs = ctrl.weights_last_text.as_deref() != Some(raw);
    if differs && (!raw.is_empty() || ctrl.weights_last_text.is_some()) {
        ctrl.weights_file_no = ctrl.weights_file_no.saturating_add(1);
        ctrl.weights_last_text = Some(raw.to_string());
    }
    if let Some(s) = sig {
        ctrl.weights_last_sig = Some(s.to_vec());
        if ctrl.weights_baseline_sig.is_none() {
            ctrl.weights_baseline_sig = Some(s.to_vec());
        }
    }
    ctrl.weights_disk_dirty = match (&ctrl.weights_baseline_sig, &ctrl.weights_last_sig) {
        (Some(b), Some(l)) => b != l,
        _ => false,
    };
    if matches!(parsed.state, fence::FileState::Loading) && ctrl.weights_armed.is_none() {
        ctrl.weights_armed = Some(ctrl.weights_file_no);
    }
    if ctrl.weights_disk_dirty && ctrl.weights_armed.is_none() {
        ctrl.weights_armed = Some(ctrl.weights_file_no);
    }
}

/// Evaluate decide() under the control lock, apply fence bits and return
/// (state_code, recompute pair, optional switch target). Switching is spawned
/// by the caller outside the lock.
fn fence_tick_locked(
    inner: &Arc<EngineInner>,
    ctrl: &mut ControlState,
    file: &fence::FileState,
) -> (u32, Option<(u64, u64)>, Option<fence::WeightsId>) {
    let cfg_fp = inner.cfg.namespace.model_fp.clone();
    let epoch_obs = ctrl
        .weights_epoch_obs
        .as_ref()
        .map(|(e, g)| (*e, g.as_str()));
    let obs = fence::Obs {
        epoch: epoch_obs,
        file,
        file_no: ctrl.weights_file_no,
        drain_no: ctrl.drain_counter,
        armed: ctrl.weights_armed,
        disk_dirty: ctrl.weights_disk_dirty,
        verified: ctrl.weights_verified.as_ref(),
    };
    let decision = fence::decide(ctrl.weights_open.as_ref(), &obs, &cfg_fp);
    let state = fence::state_code(&decision);
    let mut switch = None;
    match &decision {
        fence::Decision::Keep => {
            inner.set_block_bit(BLOCK_FENCED, false);
            ctrl.fenced = false;
        }
        fence::Decision::Reopen => {
            inner.set_block_bit(BLOCK_FENCED, false);
            ctrl.fenced = false;
            if let Some(op) = ctrl.weights_open.as_ref() {
                let id = op.id.clone();
                ctrl.weights_open = Some(fence::Open {
                    id,
                    drain_no: ctrl.drain_counter,
                });
                ctrl.weights_armed = None;
                ctrl.weights_disk_dirty = false;
                ctrl.weights_baseline_sig = ctrl.weights_last_sig.clone();
            }
        }
        fence::Decision::Switch(id) => {
            inner.set_block_bit(BLOCK_FENCED, true);
            ctrl.fenced = true;
            ctrl.switch_target = Some((id.epoch, id.gen.clone()));
            ctrl.switch_weights_id = Some(id.clone());
            ctrl.switch_pending = true;
            switch = Some(id.clone());
        }
        fence::Decision::Block(_) => {
            inner.set_block_bit(BLOCK_FENCED, true);
            ctrl.fenced = true;
        }
    }
    ctrl.weights_state = state;
    let pair = if matches!(file, fence::FileState::Ready { .. }) {
        let matched = ctrl
            .weights_verified
            .as_ref()
            .is_some_and(|v| v.drain_no == ctrl.drain_counter && v.file_no == ctrl.weights_file_no);
        if matched {
            None
        } else {
            Some((ctrl.drain_counter, ctrl.weights_file_no))
        }
    } else {
        None
    };
    (state, pair, switch)
}

fn cs05_finish_tick(
    inner: &Arc<EngineInner>,
    state: u32,
    pair: Option<(u64, u64)>,
    switch: Option<fence::WeightsId>,
) -> (u32, Option<(u64, u64)>) {
    inner.refresh_hot();
    if switch.is_some() {
        spawn_switch_task(inner.clone());
        inner.notify_dispatcher.notify_one();
    } else if state == 0 {
        inner.notify_dispatcher.notify_one();
        inner.notify_publish.notify_one();
    }
    (state, pair)
}

/// Apply parsed version-file content (and optional directory signature) to
/// the CS-05 state and run one fence_tick. File I/O must happen before this.
pub(crate) fn cs05_apply_file(
    inner: &Arc<EngineInner>,
    parsed: &fence::ParsedVersionFile,
    sig: Option<&[u8]>,
) -> (u32, Option<(u64, u64)>) {
    let (state, pair, switch) = {
        let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        update_weights_file_locked(&mut ctrl, parsed, sig);
        fence_tick_locked(inner, &mut ctrl, &parsed.state)
    };
    cs05_finish_tick(inner, state, pair, switch)
}

/// Non-CS05 fingerprint verification (static / old fenced): keep the legacy
/// weights_unverified/weights_mismatch block bits working with the new FFI.
fn legacy_weights_eval(
    inner: &Arc<EngineInner>,
    ctrl: &mut ControlState,
) -> (u32, Option<(u64, u64)>) {
    let cfg_fp = inner.cfg.namespace.model_fp.clone();
    let matched = ctrl
        .weights_verified
        .as_ref()
        .filter(|v| v.drain_no == ctrl.drain_counter && v.file_no == ctrl.weights_file_no);
    match matched {
        Some(v) if v.fp == cfg_fp => {
            inner.set_block_bit(BLOCK_WEIGHTS_UNVERIFIED, false);
            inner.set_block_bit(BLOCK_WEIGHTS_MISMATCH, false);
            ctrl.weights_state = 0;
            (0, None)
        }
        Some(_) => {
            inner.set_block_bit(BLOCK_WEIGHTS_UNVERIFIED, false);
            inner.set_block_bit(BLOCK_WEIGHTS_MISMATCH, true);
            ctrl.weights_state = 2;
            (2, None)
        }
        None => {
            inner.set_block_bit(BLOCK_WEIGHTS_MISMATCH, false);
            inner.set_block_bit(BLOCK_WEIGHTS_UNVERIFIED, true);
            ctrl.weights_state = 1;
            (1, Some((ctrl.drain_counter, ctrl.weights_file_no)))
        }
    }
}

fn write_weights_ack(path: &str, instance_id: &str, nonce: &str, state: u32) {
    if nonce.is_empty() {
        return;
    }
    let dir = format!("{path}.ack");
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let inst = if instance_id.is_empty() {
        "inst"
    } else {
        instance_id
    };
    let inst16 = &sha256_hex(inst.as_bytes())[..16];
    let boot = std::env::var("KVS3_BOOT_ID").unwrap_or_default();
    let payload = json!({"nonce": nonce, "boot": boot, "state": state});
    let tmp = format!("{dir}/.{inst16}.tmp");
    let dst = format!("{dir}/{inst16}");
    if std::fs::write(&tmp, payload.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &dst);
    }
}

fn register_field_reason(field: &str) -> (u32, &'static str) {
    match field {
        "bucket" => (BLOCK_BUCKET, "bucket"),
        "ns_id" => (BLOCK_DESCRIPTOR, "ns_id"),
        "duplicate_instance" | "duplicate" | "instance" => (BLOCK_DUPLICATE, "duplicate_instance"),
        _ => (BLOCK_DESCRIPTOR, "descriptor"),
    }
}

fn handle_register_ok(inner: &EngineInner, resp: &RegisterResponse) {
    // 200 clears only descriptor/bucket/duplicate; NONE_HASH and weights bits
    // belong to other writers and are never touched here (AV-01, CS-01).
    inner.apply_block_bits(0, BLOCK_DESCRIPTOR | BLOCK_BUCKET | BLOCK_DUPLICATE);
    inner
        .control
        .lock()
        .unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        })
        .bf16_negotiated = resp.caps.iter().any(|c| c == "bf16");
    if let Some(auth) = &resp.authority {
        let main = inner.cfg.bucket.as_str();
        let local_temp = inner.cfg.write_policy.temp_bucket.as_deref().unwrap_or("");
        let lt = if local_temp.is_empty() || local_temp == main {
            ""
        } else {
            local_temp
        };
        let rt = if auth.temp_bucket.is_empty() || auth.temp_bucket == main {
            ""
        } else {
            auth.temp_bucket.as_str()
        };
        if lt != rt {
            let old = inner.write_block.load(Ordering::Acquire);
            inner.set_write_block_bit(WRITE_BLOCK_TEMP_BUCKET, true);
            if old & WRITE_BLOCK_TEMP_BUCKET == 0 {
                inner.record_config_error(&format!(
                    "authority temp_bucket mismatch: local '{}' authority '{}'",
                    lt, rt
                ));
            }
        } else {
            inner.set_write_block_bit(WRITE_BLOCK_TEMP_BUCKET, false);
        }
        if !auth.meta_bucket.is_empty() && auth.meta_bucket != inner.cfg.catalog_meta_bucket {
            crate::logging::log_raw(format!(
                "kvs3-engine: WARNING authority meta_bucket '{}' differs from local '{}'",
                auth.meta_bucket, inner.cfg.catalog_meta_bucket
            ));
        }
    }
}

fn handle_register_409(inner: &EngineInner, ns: &NsInfo, resp: &RegisterResponse) {
    let fields: Vec<String> = if resp.fields.is_empty() {
        vec!["descriptor".to_string()]
    } else {
        resp.fields.clone()
    };
    let mut seen: Vec<&'static str> = Vec::new();
    for f in &fields {
        let (bit, reason) = register_field_reason(f);
        inner.apply_block_bits(bit, 0);
        if !seen.contains(&reason) {
            seen.push(reason);
            inner.metrics.inc_register_rejected(reason);
        }
    }
    let got_bucket = resp
        .authority
        .as_ref()
        .map(|a| a.bucket.as_str())
        .unwrap_or("");
    crate::logging::log_raw(format!(
        "kvs3-engine: register_rejected ns={} fields={:?} want_bucket={} got_bucket={}",
        ns.ns_id, fields, inner.cfg.bucket, got_bucket
    ));
}

/// Capabilities actually implemented by this engine build (CP-05/CP-07).
/// Advertise only what the client can consume: `mac_v2` has no engine
/// implementation and seg2 reads are not implemented (only legacy seg/ v1
/// reads), so neither is advertised. `bf16` is advertised because the shared
/// common decoder now supports the CP-05 wire format.
fn engine_caps(_inner: &EngineInner) -> Vec<String> {
    vec![
        "snap_fuzzy".to_string(),
        "bf16".to_string(),
        "timeline".to_string(),
        "permits".to_string(),
        "publish_replay".to_string(),
    ]
}

impl EngineInner {
    pub(crate) fn bf16_negotiated(&self) -> bool {
        self.control
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .bf16_negotiated
    }
}

async fn register_descriptor_for(
    inner: &Arc<EngineInner>,
    kvcat: &Arc<KvcatClient>,
    s3: &Arc<S3Store>,
    ns: &NsInfo,
    allow_s3_fallback: bool,
    strict_mismatch: bool,
) -> Result<(), String> {
    let descriptor = json!({
        "ns_id": ns.ns_id,
        "fmt": 1,
        "bucket": inner.cfg.bucket,
        "created_by": inner.cfg.instance_id,
        "created_at": amz_date_from_epoch(epoch_now()),
        "fields": ns.fields,
    });
    let reg_req = RegisterRequest {
        instance: inner.cfg.instance_id.clone(),
        descriptor: descriptor.clone(),
        build_id: env!("KVS3_BUILD_ID").to_string(),
        boot_id: inner.boot_id.clone(),
        caps: engine_caps(inner),
        row_bytes: inner.row_bytes as u64,
        deadline_cap_ms: inner.cfg.read_policy.deadline_cap_ms,
        timeline: inner.timeline.load(Ordering::Acquire),
    };
    match kvcat.register_req(&ns.ns_id, &reg_req).await {
        Ok((200, resp)) => {
            handle_register_ok(inner, &resp);
            return Ok(());
        }
        Ok((409, resp)) => {
            if resp.status == "duplicate_instance" {
                return Err("duplicate_instance".to_string());
            }
            handle_register_409(inner, ns, &resp);
            if strict_mismatch {
                return Err(format!("descriptor mismatch fields {:?}", resp.fields));
            }
            return Ok(());
        }
        Ok((status, _)) => return Err(format!("register status {status}")),
        Err(e) => {
            if e.contains("identity_mismatch") || e.contains("status 403") {
                inner.record_config_error(&format!("kvcat auth rejected register: {e}"));
                return Err(e);
            }
            if !allow_s3_fallback {
                return Err(format!("kvcat register unavailable: {e}"));
            }
        }
    }
    // S3 fallback: _ns/<ns_id>.json in the model bucket (static mode only).
    let key = kvs3_common::key::snap_key(&ns.ns_id)
        .map_err(|e| format!("invalid ns descriptor key: {e}"))?;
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
        inner.apply_block_bits(0, BLOCK_DESCRIPTOR | BLOCK_BUCKET);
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
            bucket: inner.cfg.bucket.clone(),
        };
        let diff = our_desc.diff_fields(&existing_desc);
        if diff.is_empty() {
            inner.apply_block_bits(0, BLOCK_DESCRIPTOR | BLOCK_BUCKET);
            Ok(())
        } else {
            inner.apply_block_bits(BLOCK_DESCRIPTOR, 0);
            inner.metrics.inc_register_rejected("descriptor");
            crate::logging::log_raw(format!(
                "kvs3-engine: descriptor mismatch fields {:?}",
                diff
            ));
            if strict_mismatch {
                Err(format!("descriptor mismatch fields {:?}", diff))
            } else {
                Ok(())
            }
        }
    } else {
        Err(format!("s3 register get status {}", existing.status))
    }
}

async fn run_startup_probe(inner: &Arc<EngineInner>, s3: &Arc<S3Store>) -> Result<(), String> {
    let res = tokio::time::timeout(
        Duration::from_secs(2),
        s3.list(&inner.cfg.bucket, Some("kv/"), Some(1), None),
    )
    .await;
    let (ok, detail) = match res {
        Ok(Ok(r)) if r.status == 200 => (true, String::new()),
        Ok(Ok(r)) => (false, format!("status {}", r.status)),
        Ok(Err(e)) => (false, format!("error {e}")),
        Err(_) => (false, "timeout".to_string()),
    };
    if ok {
        return Ok(());
    }
    let msg = format!(
        "S3 startup probe failed for bucket {}: {detail}",
        inner.cfg.bucket
    );
    if inner.cfg.startup_probe == "fail" {
        return Err(msg);
    }
    crate::logging::log_raw(format!("kvs3-engine: WARNING {msg}"));
    if detail.contains("403") {
        inner.record_config_error(
            "startup S3 probe returned 403 (ListBucket missing in instance policy?)",
        );
    }
    Ok(())
}

async fn initial_init(inner: &Arc<EngineInner>) -> Result<(), String> {
    if inner.closed.load(Ordering::Relaxed) {
        return Err("closed".into());
    }
    let s3 = {
        let existing = inner
            .control
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .s3
            .clone();
        if let Some(s) = existing {
            s
        } else {
            let s = build_s3(inner)?;
            let stamp = credentials_file_mtime(&inner.cfg);
            let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            ctrl.s3 = Some(s.clone());
            ctrl.creds_mtime = stamp;
            ctrl.creds_mtime_set = true;
            s
        }
    };
    attach_engine_endpoints(inner, &s3);
    let kvcat = {
        let existing = inner
            .control
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .kvcat
            .clone();
        if let Some(k) = existing {
            k
        } else {
            let token = load_catalog_token(&inner.cfg)?;
            let bases: Vec<String> = match &inner.cfg.features.catalog_urls {
                Some(urls) if !urls.is_empty() => urls.clone(),
                _ => vec![inner.cfg.catalog_url.clone()],
            };
            let ca = inner.cfg.features.control_tls_ca.as_deref();
            let k = Arc::new(
                KvcatClient::with_endpoints_tls_token_path(
                    bases,
                    token,
                    kvcat_client::DEFAULT_TIMEOUT_MS,
                    ca,
                    inner.cfg.catalog_token_file.clone(),
                )
                .map_err(|e| format!("control TLS setup: {e}"))?,
            );
            k.set_instance_id(&inner.cfg.instance_id);
            inner
                .control
                .lock()
                .unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                })
                .kvcat = Some(k.clone());
            k
        }
    };
    run_startup_probe(inner, &s3).await?;
    let fenced_cfg = inner.cfg.namespace.weights_epoch.starts_with("fenced");
    let start_drain = inner
        .control
        .lock()
        .unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        })
        .drain_counter;
    let mut new_ns = inner
        .ns
        .read()
        .unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        })
        .clone();
    let mut epoch = 0u64;
    let mut generation = String::new();
    let mut init_parsed: Option<fence::ParsedVersionFile> = None;
    let mut init_open: Option<fence::Open> = None;
    if fenced_cfg {
        let (e, g) = kvcat
            .epoch_info()
            .await
            .map_err(|e| format!("kvcat epoch unavailable: {e}"))?;
        epoch = e;
        generation = g;
        let wv_path = weights_version_path(inner);
        let cs05 = wv_path.is_some();
        if let Some(path) = wv_path.as_deref() {
            let parsed = fence::read_version_file(path);
            if let fence::FileState::Ready { version, fp, .. } = &parsed.state {
                let id = fence::WeightsId {
                    epoch,
                    gen: generation.clone(),
                    version: version.clone(),
                    fp: fp
                        .clone()
                        .unwrap_or_else(|| inner.cfg.namespace.model_fp.clone()),
                };
                init_open = Some(fence::Open { id, drain_no: 0 });
            }
            init_parsed = Some(parsed);
        }
        let new_id = if let Some(op) = init_open.as_ref() {
            new_ns.recompute_weights_id(&op.id)
        } else {
            new_ns.recompute_for_epoch_gen(epoch, &generation)
        };
        crate::logging::log_raw(format!(
            "kvs3-engine: fenced init epoch {epoch} generation {generation} cs05={cs05} ns {new_id}"
        ));
    }
    // Snapshot is fetched before committing the namespace; fenced mode is
    // allowed to fall back to the same namespace's S3 snapshot (R2-03).
    let snap = fetch_snapshot(inner, &kvcat, &s3, &new_ns.ns_id, true).await?;
    register_descriptor_for(inner, &kvcat, &s3, &new_ns, !fenced_cfg, false).await?;
    *inner.ns.write().unwrap_or_else(|e| {
        kvs3_sync::lock::note_poison();
        e.into_inner()
    }) = new_ns;
    // W8: a namespace change invalidates all scratch prefetch entries.
    inner.clear_prefetch_cache();
    inner.apply_decoded_snapshot(snap)?;
    {
        let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        let mut cs05_blocked = false;
        let mut cs05_opened = false;
        if fenced_cfg {
            ctrl.local_epoch = epoch;
            ctrl.local_generation = generation.clone();
            ctrl.observed_epoch = epoch;
            ctrl.observed_generation = generation.clone();
            ctrl.weights_epoch_obs = Some((epoch, generation));
            if let Some(parsed) = &init_parsed {
                update_weights_file_locked(&mut ctrl, parsed, None);
                ctrl.weights_file_no = ctrl.weights_file_no.max(1);
                if let Some(op) = init_open.take() {
                    ctrl.weights_open = Some(fence::Open {
                        id: op.id,
                        drain_no: ctrl.drain_counter,
                    });
                    ctrl.weights_armed = None;
                    ctrl.weights_state = 0;
                    cs05_opened = true;
                } else {
                    ctrl.weights_open = None;
                    ctrl.weights_state = 5;
                    cs05_blocked = true;
                }
            }
        }
        if ctrl.none_hash_mismatch {
            ctrl.none_hash_mismatch = false;
            inner.set_block_bit(BLOCK_NONE_HASH, false);
        }
        // Preserve any drain fence raised during init (R2-05).
        let keep_fence = ctrl.drain_counter != start_drain || ctrl.drained_for.is_some();
        ctrl.fenced = keep_fence || cs05_blocked;
        if cs05_blocked {
            inner.set_block_bit(BLOCK_FENCED, true);
        } else if fenced_cfg && cs05_opened {
            inner.set_block_bit(BLOCK_FENCED, keep_fence);
        }
        if !keep_fence {
            ctrl.drained_for = None;
        }
    }
    inner.ready.store(true, Ordering::Relaxed);
    inner.refresh_hot();
    Ok(())
}

async fn attempt_switch(
    inner: &Arc<EngineInner>,
    target_epoch: u64,
    target_gen: &str,
) -> Result<bool, String> {
    attempt_switch_impl(inner, target_epoch, target_gen, None).await
}

async fn attempt_switch_weights(
    inner: &Arc<EngineInner>,
    id: &fence::WeightsId,
) -> Result<bool, String> {
    attempt_switch_impl(inner, id.epoch, &id.gen, Some(id)).await
}

async fn attempt_switch_impl(
    inner: &Arc<EngineInner>,
    target_epoch: u64,
    target_gen: &str,
    weights_id: Option<&fence::WeightsId>,
) -> Result<bool, String> {
    let start_drain = inner
        .control
        .lock()
        .unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        })
        .drain_counter;
    {
        let c = inner.control.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        if target_epoch < c.local_epoch {
            return Err(format!(
                "refusing to switch to older epoch {target_epoch} < local {}",
                c.local_epoch
            ));
        }
        if target_epoch == c.local_epoch
            && !target_gen.is_empty()
            && target_gen == c.local_generation
        {
            if let Some(id) = weights_id {
                // CS-05: same epoch/generation can still require a new
                // version/fingerprint namespace.
                let same_id = c.weights_open.as_ref().map(|op| op.id.clone());
                if same_id.as_ref() == Some(id) {
                    return Ok(false);
                }
            } else if c.weights_open.is_none() {
                return Ok(false);
            }
        }
    }
    let kvcat = get_kvcat(inner)?;
    let s3 = get_s3(inner)?;
    let mut new_ns = inner
        .ns
        .read()
        .unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        })
        .clone();
    let old_ns = new_ns.ns_id.clone();
    let new_id = match weights_id {
        Some(id) => new_ns.recompute_weights_id(id),
        None => new_ns.recompute_for_epoch_gen(target_epoch, target_gen),
    };
    crate::logging::log_raw(format!(
        "kvs3-engine: epoch switch phase 1 epoch {target_epoch} generation {target_gen} ns {old_ns} -> {new_id}"
    ));
    register_descriptor_for(inner, &kvcat, &s3, &new_ns, false, true).await?;
    let snap = fetch_snapshot(inner, &kvcat, &s3, &new_id, true).await?;
    let snap_seq = snap.seq;
    let snap_keys = snap.keys;
    let filter = snap.into_filter()?;
    // All remote steps succeeded. Mark fenced during the commit window so
    // readers never observe a half-switched namespace.
    let keep_fenced = {
        let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        ctrl.fenced = true;
        ctrl.drain_counter != start_drain
    };
    *inner.ns.write().unwrap_or_else(|e| {
        kvs3_sync::lock::note_poison();
        e.into_inner()
    }) = new_ns;
    // W8: namespace switch invalidates prefetch entries whose ns_id is stale.
    inner.clear_prefetch_cache();
    {
        let mut p = inner.presence.write().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        p.reset();
        p.apply_snapshot_filter(snap_seq, filter, snap_keys);
        let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        ctrl.seq = snap_seq;
        ctrl.local_epoch = target_epoch;
        ctrl.local_generation = target_gen.to_string();
        if target_epoch >= ctrl.observed_epoch {
            ctrl.observed_epoch = target_epoch;
            if !target_gen.is_empty() {
                ctrl.observed_generation = target_gen.to_string();
            }
        }
        ctrl.report_buf = ReportBuffer::default();
        inner.frontier.clear(&inner.metrics);
        if ctrl.none_hash_mismatch {
            ctrl.none_hash_mismatch = false;
            inner.set_block_bit(BLOCK_NONE_HASH, false);
        }
        ctrl.fenced = keep_fenced;
        if keep_fenced {
            ctrl.drained_for = Some((target_epoch, target_gen.to_string()));
        } else {
            ctrl.drained_for = None;
        }
        ctrl.switch_pending = false;
        ctrl.switch_last_error.clear();
        ctrl.switch_attempts = 0;
        if let Some(id) = weights_id {
            ctrl.weights_open = Some(fence::Open {
                id: id.clone(),
                drain_no: ctrl.drain_counter,
            });
            ctrl.weights_armed = None;
            ctrl.weights_baseline_sig = ctrl.weights_last_sig.clone();
            ctrl.weights_disk_dirty = false;
            ctrl.weights_verified = None;
            inner.set_block_bit(BLOCK_FENCED, keep_fenced);
            ctrl.weights_state = if keep_fenced { 5 } else { 0 };
        }
        drop(ctrl);
        drop(p);
    }
    Ok(keep_fenced)
}

fn spawn_switch_task(inner: Arc<EngineInner>) {
    let handle = inner
        .rt_handle
        .lock()
        .unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        })
        .clone();
    let Some(handle) = handle else {
        return;
    };
    {
        let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        if ctrl.switch_in_flight {
            return;
        }
        ctrl.switch_in_flight = true;
        ctrl.switch_pending = true;
    }
    let done = Arc::new(AtomicBool::new(false));
    let done2 = done.clone();
    let g_inner = inner.clone();
    let i = inner.clone();
    kvs3_common::supervise::supervise(
        &handle,
        "switch_task",
        9,
        done,
        move |name| g_inner.fail("loop_give_up", name),
        move || {
            let inner = i.clone();
            let done2 = done2.clone();
            async move {
                let mut backoff_ms = 200u64;
                loop {
                    if inner.closed.load(Ordering::Relaxed) {
                        break;
                    }
                    let (target, wid) = {
                        let c = inner.control.lock().unwrap_or_else(|e| {
                            kvs3_sync::lock::note_poison();
                            e.into_inner()
                        });
                        (c.switch_target.clone(), c.switch_weights_id.clone())
                    };
                    let Some((te, tg)) = target else {
                        break;
                    };
                    let switch_res = match wid.as_ref() {
                        Some(id) => attempt_switch_weights(&inner, id).await,
                        None => attempt_switch(&inner, te, &tg).await,
                    };
                    match switch_res {
                        Ok(keep_fenced) => {
                            {
                                let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
                                    kvs3_sync::lock::note_poison();
                                    e.into_inner()
                                });
                                ctrl.switch_target = None;
                                ctrl.switch_weights_id = None;
                                ctrl.switch_pending = false;
                                ctrl.switch_in_flight = false;
                                ctrl.switch_attempts = 0;
                                ctrl.switch_last_error.clear();
                                ctrl.switch_retry_at = None;
                            }
                            crate::logging::log_raw(format!(
                                "kvs3-engine: epoch switch committed epoch={te} generation={tg} keep_fenced={keep_fenced}"
                            ));
                            inner.notify_dispatcher.notify_one();
                            inner.notify_publish.notify_one();
                            inner.notify_job_done.notify_waiters();
                            done2.store(true, Ordering::SeqCst);
                            return;
                        }
                        Err(e) => {
                            let attempts;
                            let still = {
                                let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
                                    kvs3_sync::lock::note_poison();
                                    e.into_inner()
                                });
                                ctrl.switch_last_error = e.clone();
                                ctrl.switch_attempts = ctrl.switch_attempts.saturating_add(1);
                                attempts = ctrl.switch_attempts;
                                ctrl.fenced = true;
                                ctrl.switch_retry_at =
                                    Some(Instant::now() + Duration::from_millis(backoff_ms));
                                ctrl.switch_target.is_some()
                            };
                            crate::logging::log_raw(format!(
                                "kvs3-engine: switch attempt {attempts} failed: {e}; retrying in {backoff_ms}ms"
                            ));
                            if !still {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                            backoff_ms = (backoff_ms * 2).min(5000);
                        }
                    }
                }
                let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                });
                ctrl.switch_in_flight = false;
                done2.store(true, Ordering::SeqCst);
            }
        },
    );
}
fn spawn_loops(inner: &Arc<EngineInner>) {
    if inner.loops_started.swap(true, Ordering::SeqCst) {
        return;
    }
    let h = inner
        .rt_handle
        .lock()
        .unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        })
        .clone();
    let Some(handle) = h else {
        return;
    };
    let stop = inner.loop_stop.clone();
    let give = |inner: &Arc<EngineInner>| {
        let g = inner.clone();
        move |name: &'static str| {
            g.fail("loop_give_up", name);
        }
    };
    {
        let i = inner.clone();
        let g = give(inner);
        kvs3_common::supervise::supervise(&handle, "delta_loop", 1, stop.clone(), g, move || {
            let i = i.clone();
            async move { delta_loop(i).await }
        });
    }
    {
        let i = inner.clone();
        let g = give(inner);
        kvs3_common::supervise::supervise(
            &handle,
            "heartbeat_loop",
            2,
            stop.clone(),
            g,
            move || {
                let i = i.clone();
                async move { heartbeat_loop(i).await }
            },
        );
    }
    {
        let i = inner.clone();
        let g = give(inner);
        kvs3_common::supervise::supervise(&handle, "report_loop", 3, stop.clone(), g, move || {
            let i = i.clone();
            async move { report_loop(i).await }
        });
    }
    {
        let i = inner.clone();
        let g = give(inner);
        kvs3_common::supervise::supervise(&handle, "switch_loop", 4, stop.clone(), g, move || {
            let i = i.clone();
            async move { switch_loop(i).await }
        });
    }
    {
        let i = inner.clone();
        let g = give(inner);
        kvs3_common::supervise::supervise(&handle, "timer_loop", 5, stop.clone(), g, move || {
            let i = i.clone();
            async move { timer_loop(i).await }
        });
    }
    {
        let i = inner.clone();
        let g = give(inner);
        kvs3_common::supervise::supervise(&handle, "publish_loop", 6, stop.clone(), g, move || {
            let i = i.clone();
            async move { publish_loop(i).await }
        });
    }
    {
        let i = inner.clone();
        let g = give(inner);
        kvs3_common::supervise::supervise(
            &handle,
            "frontier_loop",
            7,
            stop.clone(),
            g,
            move || {
                let i = i.clone();
                async move { frontier::frontier_loop(i).await }
            },
        );
    }
    {
        // One-shot DP-02 probe PUT; wrapping it in supervise() would repeat the
        // PUT forever and race with normal store writes.
        let i = inner.clone();
        handle.spawn(async move {
            use futures::FutureExt;
            let res = std::panic::AssertUnwindSafe(kvs3_common::supervise::Contain::new(
                background_probe_put(i),
            ))
            .catch_unwind()
            .await;
            if res.is_err() {
                kvs3_common::supervise::note_panic("background_probe_put");
            }
        });
    }
}

fn probe_key(inner: &EngineInner) -> String {
    kvs3_common::key::probe_key(&inner.cfg.instance_id)
}

fn log_probe_failed(op: &str, status: impl std::fmt::Display) {
    crate::logging::log_raw(format!("kvs3-engine: probe_failed op={op} status={status}"));
}

/// One background PUT of the authorized probe object after init (DP-02).
/// Failures never affect readiness; 401/403 is a configuration error.
async fn background_probe_put(inner: Arc<EngineInner>) {
    let Ok(s3) = get_s3(&inner) else {
        return;
    };
    let key = probe_key(&inner);
    let inst = inst16(&inner.cfg.instance_id);
    let headers = BTreeMap::new();
    match tokio::time::timeout(
        Duration::from_secs(2),
        s3.put(&inner.cfg.bucket, &key, inst.as_bytes(), &headers),
    )
    .await
    {
        Ok(Ok(r)) if (200..300).contains(&r.status) => {}
        Ok(Ok(r)) => {
            if r.status == 401 || r.status == 403 {
                inner.record_config_error(&format!("probe PUT status {}", r.status));
            }
            log_probe_failed("put", r.status);
        }
        Ok(Err(e)) => log_probe_failed("put", e),
        Err(_) => log_probe_failed("put", "timeout"),
    }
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
                crate::logging::log_raw(format!("kvs3-engine: background init failed: {e}"));
                tokio::time::sleep(Duration::from_secs(backoff)).await;
                backoff = (backoff * 2).min(30);
            }
        }
    }
}

pub(crate) fn release_put_accounting(inner: &Arc<EngineInner>, job: &PutJob) {
    let bytes = (job.keys.len() as u64).saturating_mul(inner.row_bytes as u64);
    {
        let mut p = inner.presence.write().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        for key in &job.keys {
            p.remove_pending_write_raw(key);
        }
    }
    let mut b = inner.budget.lock().unwrap_or_else(|e| {
        kvs3_sync::lock::note_poison();
        e.into_inner()
    });
    b.inflight_write_bytes = b.inflight_write_bytes.saturating_sub(bytes);
}

/// Complete queued jobs whose deadline already passed with FAIL_CANCELLED.
pub(crate) fn expire_queued(inner: &Arc<EngineInner>, now: Instant) -> usize {
    let (exp_reads, exp_puts) = {
        let mut q = inner.queue.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        let mut er = Vec::new();
        let mut kept_reads = Vec::with_capacity(q.reads.len());
        for j in q.reads.drain(..) {
            if j.deadline <= now {
                er.push(j);
            } else {
                kept_reads.push(j);
            }
        }
        q.reads = kept_reads;
        let mut ep = Vec::new();
        let mut kept_puts = VecDeque::new();
        while let Some(j) = q.puts.pop_front() {
            if j.deadline <= now {
                ep.push(j);
            } else {
                kept_puts.push_back(j);
            }
        }
        q.puts = kept_puts;
        (er, ep)
    };
    let count = exp_reads.len() + exp_puts.len();
    for j in exp_reads {
        let n = j.len();
        inner.push_completion(complete(
            JobKind::Load,
            j.job_id,
            j.submitted,
            None,
            vec![false; n],
            vec![FAIL_CANCELLED; n],
            0,
            false,
            Some(Outcome::QueueExpired),
            0,
        ));
    }
    for j in exp_puts {
        let n = j.keys.len();
        release_put_accounting(inner, &j);
        let seconds = j.submitted.elapsed().as_secs_f64();
        note_put(inner, FAIL_CANCELLED, n as u64, seconds);
        inner.push_completion(complete(
            JobKind::Store,
            j.job_id,
            j.submitted,
            None,
            vec![false; n],
            vec![FAIL_CANCELLED; n],
            0,
            false,
            Some(Outcome::QueueExpired),
            0,
        ));
    }
    if count > 0 {
        inner.notify_job_done.notify_waiters();
    }
    count
}

pub(crate) fn fail_queued_puts(inner: &Arc<EngineInner>, failure: u8) -> usize {
    let puts = {
        let mut q = inner.queue.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        std::mem::take(&mut q.puts)
    };
    let count = puts.len();
    for j in puts {
        let n = j.keys.len();
        release_put_accounting(inner, &j);
        let seconds = j.submitted.elapsed().as_secs_f64();
        note_put(inner, failure, n as u64, seconds);
        inner.push_completion(complete(
            JobKind::Store,
            j.job_id,
            j.submitted,
            None,
            vec![false; n],
            vec![failure; n],
            0,
            false,
            None,
            0,
        ));
    }
    if count > 0 {
        inner.notify_job_done.notify_waiters();
        inner.notify_dispatcher.notify_one();
    }
    count
}

pub(crate) fn fail_queued_reads(inner: &Arc<EngineInner>, failure: u8) -> usize {
    let reads = {
        let mut q = inner.queue.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        std::mem::take(&mut q.reads)
    };
    let count = reads.len();
    for j in reads {
        let n = j.len();
        inner.push_completion(complete(
            JobKind::Load,
            j.job_id,
            j.submitted,
            None,
            vec![false; n],
            vec![failure; n],
            0,
            false,
            None,
            0,
        ));
    }
    if count > 0 {
        inner.notify_job_done.notify_waiters();
    }
    count
}

/// Periodically re-fetch and re-apply a catalog snapshot so delta-produced
/// adds/removes entries are folded into the snapshot filter and dropped,
/// keeping Presence memory bounded. Failures only log; read_ready is untouched
/// and control.seq never regresses.
async fn maybe_compact_presence(
    inner: &Arc<EngineInner>,
    kvcat: &Arc<KvcatClient>,
    s3: &Arc<S3Store>,
    ns_id: &str,
    generation: &str,
    last_compact: &mut Instant,
) -> bool {
    if inner.current_ns_id() != ns_id || inner.current_generation() != generation {
        return false;
    }
    let (delta_len, filter_keys) = {
        let p = inner.presence.read().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        (p.add_count() + p.remove_count(), p.filter_keys())
    };
    if !should_compact_presence(delta_len, filter_keys, last_compact.elapsed()) {
        return false;
    }
    match fetch_snapshot(inner, kvcat, s3, ns_id, true).await {
        Ok(snap) => {
            if inner.current_ns_id() != ns_id || inner.current_generation() != generation {
                crate::logging::log_raw(format!(
                    "kvs3-engine: discarding stale presence-compaction snapshot for old ns {ns_id}"
                ));
                return false;
            }
            let old_seq = inner
                .control
                .lock()
                .unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                })
                .seq;
            if snap.seq < old_seq {
                crate::logging::log_raw(format!(
                    "kvs3-engine: presence-compaction snapshot seq {} behind control seq {}; keeping current state",
                    snap.seq, old_seq
                ));
                return false;
            }
            match inner.apply_decoded_snapshot(snap) {
                Ok(()) => {
                    inner
                        .control
                        .lock()
                        .unwrap_or_else(|e| {
                            kvs3_sync::lock::note_poison();
                            e.into_inner()
                        })
                        .catalog_down_start = None;
                    *last_compact = Instant::now();
                    true
                }
                Err(e) => {
                    crate::logging::log_raw(format!(
                        "kvs3-engine: presence-compaction snapshot apply failed: {e}"
                    ));
                    false
                }
            }
        }
        Err(e) => {
            crate::logging::log_raw(format!(
                "kvs3-engine: presence-compaction snapshot fetch failed: {e}"
            ));
            false
        }
    }
}

/// Apply one delta response to local presence: adds/removes first, then
/// replace the tentative claim hint set from `d.tentative` (old kvcat omits
/// it -> empty -> hints cleared).
fn apply_delta_to_presence(p: &mut Presence, d: &Delta, now_ms: u64) {
    for a in &d.adds {
        p.apply_add(&a.key, d.seq);
    }
    for r in &d.removes {
        p.apply_remove(r, d.seq);
    }
    p.set_tentative_segments(&d.tentative, now_ms, None);
}

/// Applied-state token captured before a delta response is applied. Every
/// short presence-lock hold re-verifies it so a concurrent snapshot install,
/// epoch/namespace switch or sequence advance discards the remaining entries.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DeltaToken {
    ns_id: String,
    generation: String,
    timeline: u64,
    start_seq: u64,
}

fn delta_token_valid(inner: &EngineInner, token: &DeltaToken) -> bool {
    if inner.timeline.load(Ordering::Acquire) != token.timeline {
        return false;
    }
    if inner.current_ns_id() != token.ns_id {
        return false;
    }
    let ctrl = inner.control.lock().unwrap_or_else(|e| {
        kvs3_sync::lock::note_poison();
        e.into_inner()
    });
    ctrl.local_generation == token.generation && ctrl.seq == token.start_seq
}

/// Short-lock delta application for the live loop (DP-15): at most 256
/// entries per write-lock hold, then the tentative table is replaced. The
/// applied token is checked under each write lock; returns false when the
/// remaining entries were discarded.
fn apply_delta_batched<F: FnMut()>(
    inner: &Arc<EngineInner>,
    d: &Delta,
    now_ms: u64,
    token: &DeltaToken,
    mut after_chunk: F,
) -> bool {
    let own16 = kvs3_common::key::inst16(&inner.cfg.instance_id);
    for chunk in d.adds.chunks(256) {
        let t0 = Instant::now();
        {
            let mut p = inner.presence.write().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            if !delta_token_valid(inner, token) {
                return false;
            }
            for a in chunk {
                p.apply_add(&a.key, d.seq);
            }
        }
        inner
            .metrics
            .presence_hold_us_max
            .fetch_max(t0.elapsed().as_micros() as u64, Ordering::Relaxed);
        after_chunk();
    }
    for chunk in d.removes.chunks(256) {
        let t0 = Instant::now();
        {
            let mut p = inner.presence.write().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            if !delta_token_valid(inner, token) {
                return false;
            }
            for r in chunk {
                p.apply_remove(r, d.seq);
            }
        }
        inner
            .metrics
            .presence_hold_us_max
            .fetch_max(t0.elapsed().as_micros() as u64, Ordering::Relaxed);
        after_chunk();
    }
    let t0 = Instant::now();
    {
        let mut p = inner.presence.write().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        if !delta_token_valid(inner, token) {
            return false;
        }
        p.set_tentative_segments(&d.tentative, now_ms, Some(own16.as_str()));
        // Advance applied seq under the same presence lock after re-checking
        // the token, so a reset/switch cannot be overwritten by an old delta.
        let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        if ctrl.seq != token.start_seq
            || ctrl.local_generation != token.generation
            || inner.timeline.load(Ordering::Acquire) != token.timeline
            || inner.current_ns_id() != token.ns_id
        {
            return false;
        }
        ctrl.seq = d.seq;
        ctrl.catalog_down_start = None;
    }
    inner
        .metrics
        .presence_hold_us_max
        .fetch_max(t0.elapsed().as_micros() as u64, Ordering::Relaxed);
    true
}

async fn delta_loop(inner: Arc<EngineInner>) {
    let mut interval = tokio::time::interval(Duration::from_millis(DELTA_POLL_MS));
    interval.tick().await;
    let mut last_presence_compact = Instant::now();
    let mut fails: u32 = 0;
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
        let generation = inner.current_generation();
        // CP-06: timeline switch with local seq ahead of the fork boundary
        // requests a full snapshot reload before applying further deltas.
        if inner.resync_requested.swap(false, Ordering::AcqRel) {
            match fetch_snapshot(&inner, &kvcat, &s3, &ns_id, true).await {
                Ok(snap) => {
                    if inner.current_ns_id() == ns_id
                        && inner.current_generation() == generation
                        && inner.apply_decoded_snapshot(snap).is_ok()
                    {
                        inner
                            .control
                            .lock()
                            .unwrap_or_else(|e| {
                                kvs3_sync::lock::note_poison();
                                e.into_inner()
                            })
                            .catalog_down_start = None;
                        last_presence_compact = Instant::now();
                        fails = 0;
                    }
                }
                Err(e) => crate::logging::log_raw(format!(
                    "kvs3-engine: timeline resync snapshot failed: {e}"
                )),
            }
            continue;
        }
        let seq = inner
            .control
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .seq;
        let timeline = inner.timeline.load(Ordering::Acquire);
        match kvcat
            .delta_ext(&ns_id, seq, timeline, Some(&inner.cfg.instance_id), 0)
            .await
        {
            Ok(DeltaExtResult::Delta(de)) => {
                fails = 0;
                let d = de.delta;
                if inner.current_ns_id() != ns_id || inner.current_generation() != generation {
                    crate::logging::log_raw(format!(
                        "kvs3-engine: discarding stale delta response for old ns {ns_id}"
                    ));
                    continue;
                }
                if de.timeline != 0 {
                    let old = inner.timeline.load(Ordering::Acquire);
                    if old != 0 && old != de.timeline {
                        let fork = inner.fork_seq.load(Ordering::Acquire);
                        let durable = inner.durable_seq.load(Ordering::Acquire);
                        inner.handle_timeline(de.timeline, fork, durable);
                    } else if old == 0 {
                        inner.timeline.store(de.timeline, Ordering::Release);
                    }
                }
                let token = DeltaToken {
                    ns_id: ns_id.clone(),
                    generation: generation.clone(),
                    timeline,
                    start_seq: seq,
                };
                if !apply_delta_batched(&inner, &d, mono_now_ms(), &token, || {}) {
                    crate::logging::log_raw(format!(
                        "kvs3-engine: discarding stale delta remainder for ns {ns_id}"
                    ));
                }
            }
            Ok(DeltaExtResult::TooFarBehind(_)) => {
                // 410: replay ring entries with unknown fork boundary, then
                // reload snapshot atomically; read_ready stays true during reload.
                inner.replay_all_published();
                match fetch_snapshot(&inner, &kvcat, &s3, &ns_id, true).await {
                    Ok(snap) => {
                        if inner.current_ns_id() != ns_id
                            || inner.current_generation() != generation
                        {
                            crate::logging::log_raw(format!(
                                "kvs3-engine: discarding stale snapshot reload for old ns {ns_id}"
                            ));
                            continue;
                        }
                        if let Err(e) = inner.apply_decoded_snapshot(snap) {
                            crate::logging::log_raw(format!(
                                "kvs3-engine: snapshot apply failed: {e}"
                            ));
                            continue;
                        }
                        inner
                            .control
                            .lock()
                            .unwrap_or_else(|e| {
                                kvs3_sync::lock::note_poison();
                                e.into_inner()
                            })
                            .catalog_down_start = None;
                        last_presence_compact = Instant::now();
                        fails = 0;
                        crate::logging::log_raw(
                            "kvs3-engine: catalog delta behind, snapshot reloaded".to_string(),
                        );
                    }
                    Err(e) => {
                        let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
                            kvs3_sync::lock::note_poison();
                            e.into_inner()
                        });
                        if ctrl.catalog_down_start.is_none() {
                            ctrl.catalog_down_start = Some(Instant::now());
                        }
                        crate::logging::log_raw(format!(
                            "kvs3-engine: snapshot reload failed: {e}"
                        ));
                    }
                }
            }
            Err(_) => {
                fails = fails.saturating_add(1);
                {
                    let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    });
                    if ctrl.catalog_down_start.is_none() {
                        ctrl.catalog_down_start = Some(Instant::now());
                    }
                    if ctrl.catalog_down_start.unwrap().elapsed().as_secs()
                        > CATALOG_DOWN_STOP_WRITE_S
                    {
                        drop(ctrl);
                        {
                            let mut b = inner.budget.lock().unwrap_or_else(|e| {
                                kvs3_sync::lock::note_poison();
                                e.into_inner()
                            });
                            b.write_auto_stopped = true;
                            b.sync_ok(mono_now_ms());
                        }
                    }
                }
                let backoff = (200u64.saturating_mul(1 << fails.min(4))).min(5_000);
                tokio::time::sleep(Duration::from_millis(backoff)).await;
            }
        }
        let _ = maybe_compact_presence(
            &inner,
            &kvcat,
            &s3,
            &ns_id,
            &generation,
            &mut last_presence_compact,
        )
        .await;
    }
}

/// Apply the catalog-unreachable effects of one failed heartbeat.
/// Clears the pending permit request so the DP-07 50 ms fallback cannot
/// override the 5 s degraded clamp for the rest of the outage (C010).
pub(crate) fn apply_heartbeat_err(inner: &Arc<EngineInner>, now_ms: u64) {
    inner.catalog_unreachable.store(true, Ordering::Release);
    inner.read_pending_since_ms.store(0, Ordering::Release);
    inner.last_permit_ms.store(now_ms, Ordering::Release);
    inner
        .budget
        .lock()
        .unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        })
        .on_catalog_unreachable(now_ms);
    if inner.feat.read_v2 {
        // 5 s without heartbeat: degraded clamp
        // clamp(56 / last known readers, 2, max_inflight_reads).
        let last_ok = inner.last_hb_ok_ms.load(Ordering::Relaxed);
        if last_ok == 0 || now_ms.saturating_sub(last_ok) > 5_000 {
            let readers = inner
                .budget
                .lock()
                .unwrap_or_else(|p| {
                    kvs3_sync::lock::note_poison();
                    p.into_inner()
                })
                .readers
                .max(1);
            let local = inner.cfg.io.max_inflight_reads.max(1) as u32;
            let lim = (56 / readers).clamp(2, local);
            inner.exec.set_fleet_limit(lim);
        }
    }
    inner
        .put_gate
        .set_limit(inner.cfg.io.max_inflight_puts.max(1) as u32);
    let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
        kvs3_sync::lock::note_poison();
        e.into_inner()
    });
    if ctrl.catalog_down_start.is_none() {
        ctrl.catalog_down_start = Some(Instant::now());
    }
    if ctrl.catalog_down_start.unwrap().elapsed().as_secs() > CATALOG_DOWN_STOP_WRITE_S {
        drop(ctrl);
        {
            let mut b = inner.budget.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            b.write_auto_stopped = true;
            b.sync_ok(mono_now_ms());
        }
    }
}

async fn heartbeat_loop(inner: Arc<EngineInner>) {
    let mut interval = tokio::time::interval(Duration::from_millis(HEARTBEAT_MS));
    interval.tick().await;
    let mut reregister_at = Instant::now() + Duration::from_secs(60);
    loop {
        // DP-07 HbPacer: start-read/backlog events wake the loop early; the
        // fixed 1 s cadence remains the fallback.
        tokio::select! {
            _ = interval.tick() => {}
            _ = inner.notify_heartbeat.notified() => {}
        }
        if inner.closed.load(Ordering::Relaxed) {
            return;
        }
        let Ok(kvcat) = get_kvcat(&inner) else {
            continue;
        };
        // Real backlog demand for kvcat max-min: queued + inflight bytes over
        // the closest deadline, with EMA as a floor (EF-5).
        let (queued_bytes, min_remaining_s) = if inner.feat.read_v2 {
            let (b, d) = inner.exec.demand();
            (b, d)
        } else {
            let q = inner.queue.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            let now = Instant::now();
            let mut bytes = 0u64;
            let mut min_d: Option<Duration> = None;
            for j in &q.reads {
                bytes = bytes.saturating_add(j.remaining_bytes.max(0.0) as u64);
                let d = j.deadline.saturating_duration_since(now);
                min_d = Some(min_d.map(|m| m.min(d)).unwrap_or(d));
            }
            (bytes, min_d.map(|d| d.as_secs_f64()))
        };
        inner
            .budget
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .update_read_demand(queued_bytes, min_remaining_s);
        let ns_id = inner.current_ns_id();
        let (seq, local_epoch, fenced_cfg) = {
            let ctrl = inner.control.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            (
                ctrl.seq,
                ctrl.local_epoch,
                inner.cfg.namespace.weights_epoch.starts_with("fenced"),
            )
        };
        let (read_demand, write_demand, read_used, read_backlog, put_backlog, readers_hint) = {
            let b = inner.budget.lock().unwrap_or_else(|p| {
                kvs3_sync::lock::note_poison();
                p.into_inner()
            });
            (
                b.read_demand_bytes_per_s(),
                b.static_write_rate,
                b.ema,
                queued_bytes.saturating_add(b.inflight_read_bytes),
                b.inflight_write_bytes,
                b.readers,
            )
        };
        let tentative_waiters = inner
            .presence
            .read()
            .unwrap_or_else(|p| {
                kvs3_sync::lock::note_poison();
                p.into_inner()
            })
            .tentative_count() as u32;
        let caps: Vec<String> = engine_caps(&inner);
        let req = HeartbeatRequest {
            ns: ns_id.clone(),
            epoch: if fenced_cfg { Some(local_epoch) } else { None },
            read_demand_bytes_per_s: read_demand,
            write_demand_bytes_per_s: write_demand,
            read_weight: 1.0,
            write_weight: 1.0,
            applied_seq: seq,
            ..Default::default()
        };
        let local_get = inner.cfg.io.max_inflight_reads.max(1) as u32;
        let local_put = inner.cfg.io.max_inflight_puts.max(1) as u32;
        let ext = kvcat_client::HeartbeatExtFields {
            boot_id: inner.boot_id.clone(),
            caps,
            hb_seq: inner.hb_seq.fetch_add(1, Ordering::AcqRel) + 1,
            timeline: inner.timeline.load(Ordering::Acquire),
            read_used_bytes_per_s: read_used,
            read_backlog_bytes: read_backlog,
            put_backlog_bytes: put_backlog,
            tentative_waiters,
            get_permits_held: Some(inner.exec.gate.in_use()),
            get_permits_cap: Some(local_get),
            put_permits_held: Some(inner.put_gate.in_use()),
            put_permits_cap: Some(local_put),
        };
        match kvcat
            .heartbeat_ext(&inner.cfg.instance_id, &req, &ext)
            .await
        {
            Ok(reply) => {
                let r = reply.resp;
                let now_ms = mono_now_ms();
                inner.last_hb_ok_ms.store(now_ms, Ordering::Release);
                inner.catalog_unreachable.store(false, Ordering::Release);
                let effective_read_grant = if r.read_grant_bytes_per_s > 0.0 {
                    r.read_grant_bytes_per_s
                } else if r.read_link_bytes_per_s > 0.0 {
                    r.read_link_bytes_per_s / r.read_active_instances.max(1) as f64
                } else {
                    0.0
                };
                inner
                    .budget
                    .lock()
                    .unwrap_or_else(|p| {
                        kvs3_sync::lock::note_poison();
                        p.into_inner()
                    })
                    .on_heartbeat_fields(
                        effective_read_grant,
                        reply.read_offer_bytes_per_s,
                        reply
                            .read_readers
                            .or(Some(r.read_active_instances.max(1) as u32))
                            .or(Some(readers_hint).filter(|x| *x > 0)),
                        r.write_grant_bytes_per_s,
                        r.write_enabled,
                        now_ms,
                    );
                inner.notify_budget.notify_waiters();
                if let Some(p) = reply.get_permits {
                    inner.exec.set_fleet_limit(p.min(local_get));
                } else if inner.feat.read_v2 {
                    // Legacy kvcat (no get_permits): bound v2 concurrency by
                    // the byte share in rows, never panicking when lanes < K_WAY.
                    let share = inner
                        .budget
                        .lock()
                        .unwrap_or_else(|p| {
                            kvs3_sync::lock::note_poison();
                            p.into_inner()
                        })
                        .b_share();
                    let by_bytes = (share / inner.row_bytes.max(1) as f64).floor();
                    let by_bytes = if by_bytes.is_finite() && by_bytes > 0.0 {
                        by_bytes as u32
                    } else {
                        1
                    };
                    let lim = local_get.min(by_bytes.max(crate::config::K_WAY as u32));
                    inner.exec.set_fleet_limit(lim.max(1));
                } else {
                    inner.exec.set_fleet_limit(local_get);
                }
                if let Some(p) = reply.put_permits {
                    inner.put_gate.set_limit(p.min(local_put));
                } else {
                    inner.put_gate.set_limit(local_put);
                }
                inner.last_permit_ms.store(now_ms, Ordering::Release);
                inner.read_pending_since_ms.store(0, Ordering::Release);
                kvcat.hint_leader(reply.leader.as_deref());
                inner.handle_timeline(reply.timeline, reply.fork_seq, reply.durable_seq);
                inner.prune_published();
                {
                    let mut ctrl = inner.control.lock().unwrap_or_else(|p| {
                        kvs3_sync::lock::note_poison();
                        p.into_inner()
                    });
                    ctrl.read_enabled = r.read_enabled;
                    ctrl.write_enabled = r.write_enabled;
                    ctrl.catalog_down_start = None;
                }
                {
                    let mut b = inner.budget.lock().unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    });
                    b.write_auto_stopped = false;
                    b.sync_ok(now_ms);
                }

                // Monitor the weights version file: CS-05 uses the pure
                // state machine (JSON/legacy parser), old fenced without a
                // version file keeps the legacy drain/epoch path.
                let wv_path = weights_version_path(&inner);
                let wv_configured = wv_path.is_some();
                let mut spawn_switch = false;
                if fenced_cfg && wv_configured {
                    if let Some(path) = wv_path.as_deref() {
                        let parsed = fence::read_version_file(path);
                        let sw = {
                            let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
                                kvs3_sync::lock::note_poison();
                                e.into_inner()
                            });
                            ctrl.observed_epoch = r.epoch;
                            if !r.generation.is_empty() {
                                ctrl.observed_generation = r.generation.clone();
                            }
                            ctrl.weights_epoch_obs = Some((r.epoch, r.generation.clone()));
                            update_weights_file_locked(&mut ctrl, &parsed, None);
                            let (_, _, sw) = fence_tick_locked(&inner, &mut ctrl, &parsed.state);
                            sw
                        };
                        spawn_switch = sw.is_some();
                    }
                } else {
                    let cur_wv = wv_path.as_deref().and_then(read_weights_version);
                    {
                        let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
                            kvs3_sync::lock::note_poison();
                            e.into_inner()
                        });
                        let changed_wv = match (&ctrl.last_weights_version, &cur_wv) {
                            (Some(old), Some(cur)) if old != cur => {
                                Some((old.clone(), cur.clone()))
                            }
                            _ => None,
                        };
                        if let Some((old, cur)) = changed_wv {
                            ctrl.fenced = true;
                            crate::logging::log_raw(format!(
                                "kvs3-engine: weights_version_file changed {} -> {}; fencing until epoch matches",
                                old, cur
                            ));
                        }
                        if cur_wv.is_some() {
                            ctrl.last_weights_version = cur_wv.clone();
                        }
                        ctrl.observed_epoch = r.epoch;
                        if !r.generation.is_empty() {
                            ctrl.observed_generation = r.generation.clone();
                        }
                        if fenced_cfg {
                            let local_epoch = ctrl.local_epoch;
                            let local_gen = ctrl.local_generation.clone();
                            let drained = ctrl.drained_for.clone();
                            let stale =
                                r.epoch < local_epoch || (r.epoch == local_epoch && !r.epoch_ok);
                            let gen_changed = !r.generation.is_empty()
                                && r.generation != local_gen
                                && (local_gen.is_empty() || r.epoch >= local_epoch);
                            let newer = !stale && (r.epoch > local_epoch || gen_changed);
                            if stale {
                                ctrl.fenced = true;
                                crate::logging::log_raw(format!(
                                    "kvs3-engine: stale epoch {} (local {}) generation '{}' (local '{}') or epoch mismatch; staying fenced",
                                    r.epoch, local_epoch, r.generation, local_gen
                                ));
                            } else if newer {
                                let wv_ok = weights_version_confirmed(
                                    wv_configured,
                                    reply.weights_version.as_deref(),
                                    cur_wv.as_deref(),
                                    r.epoch,
                                    &r.generation,
                                );
                                let drain_ok = can_switch_to_target(
                                    r.epoch,
                                    &r.generation,
                                    &drained,
                                    wv_configured,
                                    wv_ok,
                                );
                                if drain_ok {
                                    ctrl.switch_target = Some((r.epoch, r.generation.clone()));
                                    ctrl.switch_weights_id = None;
                                    ctrl.switch_pending = true;
                                    ctrl.fenced = true;
                                    spawn_switch = true;
                                } else {
                                    ctrl.fenced = true;
                                    ctrl.switch_pending = true;
                                    ctrl.switch_last_error = if wv_configured && drained.is_some() {
                                        format!(
                                            "weights_version_file not confirmed for epoch {}",
                                            r.epoch
                                        )
                                    } else {
                                        format!(
                                            "waiting for drain after observing epoch {} (local {})",
                                            r.epoch, local_epoch
                                        )
                                    };
                                    crate::logging::log_raw(format!(
                                        "kvs3-engine: epoch {} generation '{}' available but switch not permitted ({}); staying fenced",
                                        r.epoch, r.generation, ctrl.switch_last_error
                                    ));
                                }
                            }
                        }
                    }
                }
                if spawn_switch {
                    spawn_switch_task(inner.clone());
                }
                if inner.nh_dirty.swap(false, Ordering::SeqCst) {
                    if let (Ok(s3), Ok(kvcat2)) = (get_s3(&inner), get_kvcat(&inner)) {
                        let ns = inner
                            .ns
                            .read()
                            .unwrap_or_else(|e| {
                                kvs3_sync::lock::note_poison();
                                e.into_inner()
                            })
                            .clone();
                        let allow_fallback = !fenced_cfg;
                        if let Err(e) = register_descriptor_for(
                            &inner,
                            &kvcat2,
                            &s3,
                            &ns,
                            allow_fallback,
                            false,
                        )
                        .await
                        {
                            crate::logging::log_raw(format!(
                                "kvs3-engine: none_hash re-register failed: {e}"
                            ));
                            inner.nh_dirty.store(true, Ordering::SeqCst);
                        }
                    }
                }
            }
            Err(_) => {
                apply_heartbeat_err(&inner, mono_now_ms());
            }
        }
        // AV-01: while a registration rejection bit is set, retry registration
        // every 60 s (+/-20%); a 200 clears the reject bits automatically.
        let blocked = inner.block.load(Ordering::Relaxed)
            & (BLOCK_DESCRIPTOR | BLOCK_BUCKET | BLOCK_DUPLICATE)
            != 0
            || inner.write_block.load(Ordering::Relaxed) & WRITE_BLOCK_TEMP_BUCKET != 0;
        if !blocked {
            reregister_at = Instant::now() + Duration::from_secs(60);
        } else if Instant::now() >= reregister_at {
            let jitter_ms = 48_000 + (mono_now_ms() % 24_000);
            reregister_at = Instant::now() + Duration::from_millis(jitter_ms);
            if let (Ok(s3), Ok(kvcat2)) = (get_s3(&inner), get_kvcat(&inner)) {
                let ns = inner
                    .ns
                    .read()
                    .unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    })
                    .clone();
                let allow_fallback = !inner.cfg.namespace.weights_epoch.starts_with("fenced");
                if let Err(e) =
                    register_descriptor_for(&inner, &kvcat2, &s3, &ns, allow_fallback, false).await
                {
                    crate::logging::log_raw(format!(
                        "kvs3-engine: periodic re-register failed: {e}"
                    ));
                }
            }
        }
    }
}

/// Convert buffered compact access keys to kid strings for ReportRequest.
/// Runs only on the 1 Hz report batch path, never per GET object.
fn access_report_kids(keys: &[PresKey]) -> Vec<String> {
    keys.iter().map(PresKey::to_kid_string).collect()
}

/// Requeue access keys after a failed report, bounded by REPORT_ACCESS_CAP.
/// Returns the number dropped due to a full buffer (accounted in metrics).
fn requeue_access_keys(buf: &mut ReportBuffer, keys: Vec<PresKey>) -> u64 {
    let room = REPORT_ACCESS_CAP.saturating_sub(buf.access.len());
    let dropped = keys.len().saturating_sub(room) as u64;
    if room > 0 {
        buf.access.extend(keys.into_iter().take(room));
    }
    dropped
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
        let generation = inner.current_generation();
        let (req, access_keys) = {
            let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            let buf = std::mem::take(&mut ctrl.report_buf);
            let access_keys = buf.access;
            let access = access_report_kids(&access_keys);
            (
                ReportRequest {
                    instance: inner.cfg.instance_id.clone(),
                    applied_seq: ctrl.seq,
                    access,
                    absent: buf.absent,
                    corrupt: buf.corrupt,
                    frontier: Vec::new(),
                },
                access_keys,
            )
        };
        if req.access.is_empty() && req.absent.is_empty() && req.corrupt.is_empty() {
            continue;
        }
        match kvcat.report(&ns_id, &req).await {
            Ok(_resp) => {
                if inner.current_ns_id() != ns_id || inner.current_generation() != generation {
                    crate::logging::log_raw(format!(
                        "kvs3-engine: discarding stale report response for old ns {ns_id}"
                    ));
                    continue;
                }
            }
            Err(_) => {
                let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                });
                if inner.current_ns_id() != ns_id {
                    continue;
                }
                let room = |len: usize| REPORT_BUF_CAP.saturating_sub(len);
                let r = room(ctrl.report_buf.absent.len());
                if r > 0 {
                    ctrl.report_buf
                        .absent
                        .extend(req.absent.into_iter().take(r));
                }
                let r = room(ctrl.report_buf.corrupt.len());
                if r > 0 {
                    ctrl.report_buf
                        .corrupt
                        .extend(req.corrupt.into_iter().take(r));
                }
                let access_dropped = requeue_access_keys(&mut ctrl.report_buf, access_keys);
                if access_dropped > 0 {
                    inner.metrics.add_report_access_dropped(access_dropped);
                }
            }
        }
    }
}

/// Drop guard for a taken publish batch: requeues on cancellation (future
/// dropped mid-RPC) unless the batch was acknowledged and committed.
struct PublishBatchGuard {
    inner: Arc<EngineInner>,
    ns_id: String,
    generation: String,
    objs: Option<Vec<ObjMeta>>,
}

impl PublishBatchGuard {
    fn new(inner: Arc<EngineInner>, ns_id: String, generation: String, objs: Vec<ObjMeta>) -> Self {
        Self {
            inner,
            ns_id,
            generation,
            objs: Some(objs),
        }
    }
    fn commit(&mut self) {
        self.objs.take();
    }
}

impl Drop for PublishBatchGuard {
    fn drop(&mut self) {
        let Some(objs) = self.objs.take() else {
            return;
        };
        let inner = &self.inner;
        let same_ns =
            inner.current_ns_id() == self.ns_id && inner.current_generation() == self.generation;
        if same_ns {
            let drops2 = {
                let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                });
                ctrl.pending_publishes.requeue(&self.ns_id, objs)
            };
            if drops2.count > 0 {
                inner.metrics.dropped_publish_queue_full(drops2.count);
                crate::logging::log_raw(format!(
                    "kvs3-engine: dropped {} publish(es) (full queue)",
                    drops2.count
                ));
            }
            if drops2.bytes > 0 {
                inner.metrics.add_put_orphan_bytes(drops2.bytes);
            }
        } else {
            let objs_len = objs.len() as u64;
            let objs_bytes: u64 = objs.iter().map(|o| o.len as u64).sum();
            if objs_len > 0 {
                inner.metrics.dropped_publish_stale_ns(objs_len);
                crate::logging::log_raw(format!(
                    "kvs3-engine: dropped {objs_len} publish(es) (stale ns)"
                ));
                if objs_bytes > 0 {
                    inner.metrics.add_put_orphan_bytes(objs_bytes);
                }
            }
        }
    }
}

/// Drop guard for a taken release batch: requeues on cancellation unless
/// committed after a successful RPC.
struct ReleaseBatchGuard {
    inner: Arc<EngineInner>,
    ns_id: String,
    generation: String,
    keys: Option<Vec<String>>,
}

impl ReleaseBatchGuard {
    fn new(inner: Arc<EngineInner>, ns_id: String, generation: String, keys: Vec<String>) -> Self {
        Self {
            inner,
            ns_id,
            generation,
            keys: Some(keys),
        }
    }
    fn commit(&mut self) {
        self.keys.take();
    }
}

impl Drop for ReleaseBatchGuard {
    fn drop(&mut self) {
        let Some(keys) = self.keys.take() else {
            return;
        };
        let inner = &self.inner;
        if inner.current_ns_id() == self.ns_id && inner.current_generation() == self.generation {
            let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            for k in keys {
                if ctrl.pending_releases.len() < PENDING_RELEASES_CAP {
                    ctrl.pending_releases.push((self.ns_id.clone(), k));
                }
            }
        }
    }
}

/// Background async publish/release flush (EF-12 + C-8). Completion never
/// waits for kvcat publish/release RTTs; failed batches stay in bounded
/// pending queues and are retried with backoff by this loop.
/// Flush one bounded publish batch and one release batch. Returns false when
/// a publish/release RPC failed and the entries were requeued for retry.
async fn flush_pending_publishes(inner: &Arc<EngineInner>) -> bool {
    let _guard = inner.publish_mu.lock().await;
    let ns_id = inner.current_ns_id();
    let generation = inner.current_generation();
    let (objs, stale_drops) = {
        let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        let orig = ctrl.pending_publishes.take_all();
        let (max_objs, max_bytes) = if inner.publish_row_mode.load(Ordering::Relaxed) {
            (32usize, PUBLISH_BATCH_MAX_BYTES)
        } else {
            (PUBLISH_BATCH_MAX_OBJS, PUBLISH_BATCH_MAX_BYTES)
        };
        let (matched, keep, stale) =
            select_publish_batch_with_limits(orig, &ns_id, max_objs, max_bytes);
        ctrl.pending_publishes.load(keep);
        (matched, stale)
    };
    if stale_drops.count > 0 {
        inner.metrics.dropped_publish_stale_ns(stale_drops.count);
        crate::logging::log_raw(format!(
            "kvs3-engine: dropped {} stale-ns publish(es)",
            stale_drops.count
        ));
    }
    if stale_drops.bytes > 0 {
        inner.metrics.add_put_orphan_bytes(stale_drops.bytes);
    }
    let mut all_ok = true;
    let mut pguard = PublishBatchGuard::new(inner.clone(), ns_id.clone(), generation.clone(), objs);
    if let Some(objs) = pguard.objs.as_deref() {
        if !objs.is_empty() {
            let mut ok = false;
            if let Ok(kvcat) = get_kvcat(inner) {
                if let Ok(Ok(ack)) = tokio::time::timeout(
                    Duration::from_millis(2000),
                    kvcat.publish_ack(&ns_id, &inner.cfg.instance_id, objs),
                )
                .await
                {
                    inner.record_publish_ack(&ns_id, objs, &ack);
                    ok = true;
                }
            }
            if ok {
                pguard.commit();
                if inner.current_ns_id() != ns_id {
                    crate::logging::log_raw(format!(
                        "kvs3-engine: publish completed for previous ns {ns_id}"
                    ));
                }
            } else {
                all_ok = false;
                // Guard drop requeues the taken batch (older entries lose to
                // newer same-key entries; retries are unlimited).
                drop(pguard);
            }
        } else {
            pguard.commit();
        }
    }
    // Releases: best-effort async; TTL expiry on kvcat is the safety net.
    let (keys, stale_releases) = {
        let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        let orig = std::mem::take(&mut ctrl.pending_releases);
        let mut keep = Vec::with_capacity(orig.len());
        let mut matched = Vec::new();
        let mut stale = 0u64;
        for (ns, k) in orig {
            if ns == ns_id {
                if matched.len() < 500 {
                    matched.push(k);
                } else {
                    keep.push((ns, k));
                }
            } else {
                stale += 1;
            }
        }
        ctrl.pending_releases = keep;
        (matched, stale)
    };
    if stale_releases > 0 {
        crate::logging::log_raw(format!(
            "kvs3-engine: dropped {stale_releases} stale-ns release(s)"
        ));
    }
    let mut rguard = ReleaseBatchGuard::new(inner.clone(), ns_id.clone(), generation.clone(), keys);
    if let Some(keys) = rguard.keys.as_deref() {
        if !keys.is_empty() {
            let mut ok = false;
            if let Ok(kvcat) = get_kvcat(inner) {
                ok = tokio::time::timeout(
                    Duration::from_millis(2000),
                    kvcat.release(&ns_id, &inner.cfg.instance_id, keys),
                )
                .await
                .map(|r| r.is_ok())
                .unwrap_or(false);
            }
            if ok {
                rguard.commit();
            } else {
                all_ok = false;
                drop(rguard);
            }
        } else {
            rguard.commit();
        }
    }
    all_ok
}

/// Loop publish/release flushes until both queues are empty or `budget`
/// elapses. Never wraps an in-flight flush in an outer timeout (cancellation
/// would lose the taken batch; guards requeue on drop, but we keep the RPC).
pub(crate) async fn flush_pending_until_empty_or(inner: &Arc<EngineInner>, budget: Duration) {
    let deadline = Instant::now() + budget;
    loop {
        let empty = {
            let c = inner.control.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            c.pending_publishes.is_empty() && c.pending_releases.is_empty()
        };
        if empty || Instant::now() >= deadline {
            break;
        }
        let ok = flush_pending_publishes(inner).await;
        if !ok {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

async fn publish_loop(inner: Arc<EngineInner>) {
    let mut interval = tokio::time::interval(Duration::from_millis(50));
    interval.tick().await;
    let mut backoff_ms: u64 = 0;
    let mut retry_at: Option<Instant> = None;
    loop {
        tokio::select! {
            _ = interval.tick() => {}
            _ = inner.notify_publish.notified() => {}
        }
        if inner.closed.load(Ordering::Relaxed) {
            return;
        }
        let has_pending = {
            let ctrl = inner.control.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            !ctrl.pending_publishes.is_empty() || !ctrl.pending_releases.is_empty()
        };
        if !has_pending {
            backoff_ms = 0;
            retry_at = None;
            continue;
        }
        if let Some(at) = retry_at {
            if Instant::now() < at {
                // 200ms fallback ticks and notify_publish must not bypass the
                // exponential backoff.
                continue;
            }
        }
        let ok = flush_pending_publishes(&inner).await;
        let still_pending = {
            let ctrl = inner.control.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            !ctrl.pending_publishes.is_empty() || !ctrl.pending_releases.is_empty()
        };
        if !still_pending {
            backoff_ms = 0;
            retry_at = None;
        } else if ok {
            // Progress: reset backoff and immediately drain remaining batches.
            backoff_ms = 0;
            retry_at = None;
            inner.notify_publish.notify_one();
        } else {
            backoff_ms = next_publish_backoff_ms(backoff_ms);
            retry_at = Some(Instant::now() + Duration::from_millis(backoff_ms));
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
        let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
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
        // Queued expiry and write-not-ready fast-fail also driven from timer,
        // so jobs do not linger even if dispatcher wakes are delayed.
        expire_queued(&inner, Instant::now());
        if !inner.write_gate_ready() {
            let q_puts = inner
                .queue
                .lock()
                .unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                })
                .puts
                .len();
            if q_puts > 0 {
                fail_queued_puts(&inner, FAIL_SKIPPED);
            }
        }
        // Credentials file refresh (C-2 residual).
        if inner.cfg.credentials_file.is_some() {
            let cur = credentials_file_mtime(&inner.cfg);
            let need = {
                let c = inner.control.lock().unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                });
                c.creds_mtime_set && c.creds_mtime != cur
            };
            if need {
                match refresh_s3_credentials(&inner) {
                    Ok(_) => crate::logging::log_raw(
                        "kvs3-engine: S3 credentials reloaded from file".to_string(),
                    ),
                    Err(e) => crate::logging::log_raw(format!(
                        "kvs3-engine: S3 credentials reload failed: {e}"
                    )),
                }
            }
        }
        inner
            .budget
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .sample_tick(now_ms);
        inner.refresh_hot();
        inner.notify_budget.notify_waiters();
        {
            let mut p = inner.presence.write().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            p.prune_delta();
            p.prune_expired(now_ms);
        }
        let now_s = now_ms as f64 / 1000.0;
        let (need_read, need_write) = {
            let mut br = inner.breaker.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            let mut bw = inner.write_breaker.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            let nr = if br.state(now_s) == BreakerState::HalfOpen {
                br.allow_probe(now_s)
            } else {
                false
            };
            let nw = if bw.state(now_s) == BreakerState::HalfOpen {
                bw.allow_probe(now_s)
            } else {
                false
            };
            (nr, nw)
        };
        let pkey = probe_key(&inner);
        let inst = inst16(&inner.cfg.instance_id);
        if need_read {
            let ok = if let Ok(s3) = get_s3(&inner) {
                match tokio::time::timeout(
                    Duration::from_millis(2000),
                    s3.head(&inner.cfg.bucket, &pkey),
                )
                .await
                {
                    Ok(Ok(resp)) => {
                        let ok = resp.status == 200 || resp.status == 404;
                        if !ok {
                            if resp.status == 401 || resp.status == 403 {
                                inner.record_config_error(&format!(
                                    "read probe HEAD status {}",
                                    resp.status
                                ));
                            }
                            log_probe_failed("head", resp.status);
                        }
                        ok
                    }
                    Ok(Err(e)) => {
                        log_probe_failed("head", e);
                        false
                    }
                    Err(_) => {
                        log_probe_failed("head", "timeout");
                        false
                    }
                }
            } else {
                false
            };
            let now_s2 = mono_now_ms() as f64 / 1000.0;
            inner
                .breaker
                .lock()
                .unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                })
                .record_probe(now_s2, ok);
        }
        if need_write {
            // Authorized write probe: PUT 16 bytes (inst16) to the same probe
            // object; 2xx is alive.
            let ok = if let Ok(s3) = get_s3(&inner) {
                let headers = BTreeMap::new();
                match tokio::time::timeout(
                    Duration::from_millis(2000),
                    s3.put(&inner.cfg.bucket, &pkey, inst.as_bytes(), &headers),
                )
                .await
                {
                    Ok(Ok(resp)) => {
                        let ok = (200..300).contains(&resp.status);
                        if !ok {
                            if resp.status == 401 || resp.status == 403 {
                                inner.record_config_error(&format!(
                                    "write probe PUT status {}",
                                    resp.status
                                ));
                            }
                            log_probe_failed("put", resp.status);
                        }
                        ok
                    }
                    Ok(Err(e)) => {
                        log_probe_failed("put", e);
                        false
                    }
                    Err(_) => {
                        log_probe_failed("put", "timeout");
                        false
                    }
                }
            } else {
                false
            };
            let now_s2 = mono_now_ms() as f64 / 1000.0;
            inner
                .write_breaker
                .lock()
                .unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                })
                .record_probe(now_s2, ok);
        }
    }
}

/// Decide whether the current drain/version observations permit switching to
/// the target (epoch, generation).
pub(crate) fn can_switch_to_target(
    target_epoch: u64,
    target_gen: &str,
    drained: &Option<(u64, String)>,
    wv_configured: bool,
    wv_ok: bool,
) -> bool {
    let drained_match = match drained {
        Some((e, g)) => {
            *e == target_epoch && (g.is_empty() || target_gen.is_empty() || g == target_gen)
        }
        None => false,
    };
    if wv_configured {
        // weights_version_file is authoritative confirmation that the new
        // weights are loaded; a drain must still have occurred.
        drained.is_some() && wv_ok
    } else {
        drained_match
    }
}

/// Pick the next queued job to dispatch. Reads have no job-level active cap;
/// object concurrency is enforced by get_sem/budget. Queued PUTs may start
/// under continuous reads once aged, bounded by max_active_puts (R2-18/19).
pub(crate) fn select_next_job(
    inner: &Arc<EngineInner>,
    q: &mut QueueState,
    now: Instant,
    read_breaker_closed: bool,
    write_ready: bool,
    write_gate: bool,
) -> Option<Result<GetJob, PutJob>> {
    let max_active_puts = inner.cfg.io.max_inflight_puts.max(1) * 2;
    let mut best: Option<(usize, f64)> = None;
    if read_breaker_closed {
        for (i, j) in q.reads.iter().enumerate() {
            let p = sched::priority(
                j.remaining_bytes,
                now.duration_since(j.submitted).as_secs_f64(),
            );
            if best.map(|(_, bp)| p < bp).unwrap_or(true) {
                best = Some((i, p));
            }
        }
    }
    let oldest_wait = q
        .puts
        .front()
        .map(|j| now.duration_since(j.submitted).as_secs_f64())
        .unwrap_or(0.0);
    let write_ok =
        !q.puts.is_empty() && q.active_puts < max_active_puts && write_ready && write_gate;
    let write_aged_ready = write_ok
        && sched::should_start_write(q.reads.len(), q.puts.len(), oldest_wait)
        && oldest_wait >= sched::WRITE_AGING_S;
    if let Some((i, _)) = best {
        if write_aged_ready {
            let job = q.puts.pop_front().unwrap();
            q.active_jobs += 1;
            q.active_puts += 1;
            return Some(Err(job));
        }
        let job = q.reads.remove(i);
        q.active_jobs += 1;
        q.active_reads += 1;
        Some(Ok(job))
    } else if write_ok && sched::should_start_write(q.reads.len(), q.puts.len(), oldest_wait) {
        let job = q.puts.pop_front().unwrap();
        q.active_jobs += 1;
        q.active_puts += 1;
        Some(Err(job))
    } else {
        None
    }
}

async fn dispatcher_loop(inner: Arc<EngineInner>) {
    loop {
        if inner.closed.load(Ordering::Relaxed) {
            return;
        }
        expire_queued(&inner, Instant::now());
        if inner.draining.load(Ordering::Relaxed) {
            let flush_until = inner.drain_flush_until_ms.load(Ordering::Relaxed);
            let flushing = inner.drain_cancel_queued.load(Ordering::Relaxed)
                && flush_until != 0
                && mono_now_ms() < flush_until;
            let drained_finish = !inner.drain_cancel_queued.load(Ordering::Relaxed);
            if !flushing && !drained_finish {
                let _ = tokio::time::timeout(
                    Duration::from_millis(20),
                    inner.notify_dispatcher.notified(),
                )
                .await;
                continue;
            }
        }
        let exec_failed = inner.exec.bits.load(Ordering::Acquire) & read_exec::EXEC_FAILED != 0;
        if exec_failed {
            // AV-06: FAILED stops admitting new work; queued legacy jobs get
            // their contract completions (reads 5, writes 7).
            fail_queued_reads(&inner, FAIL_LOCAL);
            fail_queued_puts(&inner, FAIL_SKIPPED);
            let _ = tokio::time::timeout(
                Duration::from_millis(20),
                inner.notify_dispatcher.notified(),
            )
            .await;
            continue;
        }
        let read_breaker_closed = inner.read_breaker_closed();
        if !read_breaker_closed {
            // R2-35: when the read breaker is open, complete queued read jobs
            // immediately instead of leaving them to expire.
            fail_queued_reads(&inner, FAIL_CANCELLED);
        }
        let write_ready = inner.is_write_ready();
        let write_gate = inner.write_gate_ready();
        let q_puts = inner
            .queue
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .puts
            .len();
        if q_puts > 0 && !write_gate {
            // R2-37: fast-fail queued PUTs when writes are not ready.
            fail_queued_puts(&inner, FAIL_SKIPPED);
        }
        let next: Option<Result<GetJob, PutJob>> = {
            let mut q = inner.queue.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            let now = Instant::now();
            select_next_job(
                &inner,
                &mut q,
                now,
                read_breaker_closed,
                write_ready,
                write_gate,
            )
        };
        match next {
            Some(Ok(job)) => {
                let inner2 = inner.clone();
                let job_id = job.job_id;
                let n = job.len();
                let submitted = job.submitted;
                tokio::spawn(async move {
                    use futures::FutureExt;
                    let started = Instant::now();
                    let comp = std::panic::AssertUnwindSafe(get::run_get_job(inner2.clone(), job))
                        .catch_unwind()
                        .await
                        .unwrap_or_else(|_| {
                            complete(
                                JobKind::Load,
                                job_id,
                                submitted,
                                Some(started),
                                vec![false; n],
                                vec![FAIL_TRANSIENT; n],
                                0,
                                false,
                                Some(Outcome::Error),
                                0,
                            )
                        });
                    inner2.push_completion(comp);
                    {
                        let mut q = inner2.queue.lock().unwrap_or_else(|e| {
                            kvs3_sync::lock::note_poison();
                            e.into_inner()
                        });
                        q.active_jobs = q.active_jobs.saturating_sub(1);
                        q.active_reads = q.active_reads.saturating_sub(1);
                    }
                    inner2.notify_job_done.notify_waiters();
                    inner2.notify_dispatcher.notify_one();
                });
            }
            Some(Err(job)) => {
                let inner2 = inner.clone();
                let job_id = job.job_id;
                let n = job.keys.len();
                let submitted = job.submitted;
                tokio::spawn(async move {
                    use futures::FutureExt;
                    let started = Instant::now();
                    let comp = std::panic::AssertUnwindSafe(put::run_put_job(inner2.clone(), job))
                        .catch_unwind()
                        .await
                        .unwrap_or_else(|_| {
                            complete(
                                JobKind::Store,
                                job_id,
                                submitted,
                                Some(started),
                                vec![false; n],
                                vec![FAIL_TRANSIENT; n],
                                0,
                                false,
                                Some(Outcome::Error),
                                0,
                            )
                        });
                    inner2.push_completion(comp);
                    {
                        let mut q = inner2.queue.lock().unwrap_or_else(|e| {
                            kvs3_sync::lock::note_poison();
                            e.into_inner()
                        });
                        q.active_jobs = q.active_jobs.saturating_sub(1);
                        q.active_puts = q.active_puts.saturating_sub(1);
                    }
                    inner2.notify_job_done.notify_waiters();
                    inner2.notify_dispatcher.notify_one();
                });
            }
            None => {
                let sleep_ms = {
                    let q = inner.queue.lock().unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    });
                    if !q.reads.is_empty() || !q.puts.is_empty() {
                        10u64
                    } else {
                        100u64
                    }
                };
                tokio::select! {
                    _ = inner.notify_dispatcher.notified() => {}
                    _ = tokio::time::sleep(Duration::from_millis(sleep_ms)) => {}
                }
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
    pub failures: Vec<u8>,
    outcome: Outcome,
    #[pyo3(get)]
    pub bytes: u64,
    #[pyo3(get)]
    pub seconds: f64,
    #[pyo3(get)]
    pub queue_seconds: f64,
    #[pyo3(get)]
    pub service_seconds: f64,
    #[pyo3(get)]
    pub retries: u32,
    #[pyo3(get)]
    pub finished_at: f64,
    #[pyo3(get)]
    pub release_token: u64,
}

#[pymethods]
impl Completion {
    #[getter]
    fn failures<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.failures.iter().map(|&c| u32::from(c)))
    }

    #[getter]
    fn outcome(&self) -> &'static str {
        self.outcome.as_str()
    }
}

impl From<CompletionData> for Completion {
    fn from(c: CompletionData) -> Self {
        Self {
            job_id: c.job_id,
            ok: c.ok,
            failures: c.failures,
            outcome: c.outcome,
            bytes: c.bytes,
            seconds: c.seconds,
            queue_seconds: c.queue_seconds,
            service_seconds: c.service_seconds,
            retries: c.retries,
            finished_at: c.finished_at,
            release_token: c.release_token,
        }
    }
}

#[derive(Deserialize)]
struct PutMetaWire {
    #[serde(default)]
    key: String,
    #[serde(default)]
    pos: u32,
    #[serde(default)]
    parent: Option<String>,
    #[serde(default)]
    class: Option<String>,
}

/// Region identity for duplicate start detection (AV-06).
#[derive(Clone, Debug, PartialEq, Eq)]
struct RegionSpec {
    addr: usize,
    rows: usize,
    len: Option<usize>,
}

#[derive(Debug)]
enum LifeSt {
    Created,
    Starting(RegionSpec),
    Started(RegionSpec),
    Closing,
    Closed,
}

enum EnterStart {
    Run,
    AlreadySame,
    Conflict,
    Closed,
}

enum EnterClose {
    Run,
    Done,
}

/// Lifecycle state machine (AV-06): state transitions happen under a short
/// mutex/Condvar never held across GIL release, runtime joins or callbacks.
struct Lifecycle {
    st: Mutex<LifeSt>,
    cv: Condvar,
}

impl Lifecycle {
    fn new() -> Self {
        Self {
            st: Mutex::new(LifeSt::Created),
            cv: Condvar::new(),
        }
    }

    fn enter_start(&self, spec: &RegionSpec) -> EnterStart {
        let mut st = self.st.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        loop {
            match &*st {
                LifeSt::Created => {
                    *st = LifeSt::Starting(spec.clone());
                    return EnterStart::Run;
                }
                LifeSt::Starting(_) | LifeSt::Closing => {
                    st = self.cv.wait(st).unwrap_or_else(|p| {
                        kvs3_sync::lock::note_poison();
                        p.into_inner()
                    });
                }
                LifeSt::Started(cur) => {
                    return if cur == spec {
                        EnterStart::AlreadySame
                    } else {
                        EnterStart::Conflict
                    };
                }
                LifeSt::Closed => return EnterStart::Closed,
            }
        }
    }

    fn finish_start(&self, ok: bool) {
        let mut st = self.st.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        if let LifeSt::Starting(spec) = std::mem::replace(&mut *st, LifeSt::Created) {
            *st = if ok {
                LifeSt::Started(spec)
            } else {
                LifeSt::Created
            };
        }
        self.cv.notify_all();
    }

    fn enter_close(&self) -> EnterClose {
        let mut st = self.st.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        loop {
            match &*st {
                LifeSt::Starting(_) | LifeSt::Closing => {
                    st = self.cv.wait(st).unwrap_or_else(|p| {
                        kvs3_sync::lock::note_poison();
                        p.into_inner()
                    });
                }
                LifeSt::Created | LifeSt::Started(_) => {
                    *st = LifeSt::Closing;
                    return EnterClose::Run;
                }
                LifeSt::Closed => return EnterClose::Done,
            }
        }
    }

    fn finish_close(&self) {
        let mut st = self.st.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        *st = LifeSt::Closed;
        self.cv.notify_all();
    }

    #[cfg(test)]
    fn state_name(&self) -> &'static str {
        let st = self.st.lock().unwrap();
        match &*st {
            LifeSt::Created => "created",
            LifeSt::Starting(_) => "starting",
            LifeSt::Started(_) => "started",
            LifeSt::Closing => "closing",
            LifeSt::Closed => "closed",
        }
    }
}

type FpRequestTuple = (Option<u32>, String, Option<(u64, u64)>);

struct CloseFinish<'a> {
    life: &'a Lifecycle,
}
impl Drop for CloseFinish<'_> {
    fn drop(&mut self) {
        self.life.finish_close();
    }
}

struct StartFinish<'a> {
    life: &'a Lifecycle,
    ok: bool,
}
impl Drop for StartFinish<'_> {
    fn drop(&mut self) {
        self.life.finish_start(self.ok);
    }
}

#[pyclass]
pub struct Engine {
    inner: Arc<EngineInner>,
    runtime: Mutex<Option<tokio::runtime::Runtime>>,
    /// AV-06 lifecycle state machine; never held across allow_threads/join.
    lifecycle: Lifecycle,
}

impl Engine {
    fn guard<R>(&self, what: &'static str, safe: R, f: impl FnOnce() -> R) -> R {
        let _scope = enter_current_engine(Arc::as_ptr(&self.inner));
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
            Ok(v) => v,
            Err(p) => {
                let msg = if let Some(s) = p.downcast_ref::<&str>() {
                    (*s).to_string()
                } else if let Some(s) = p.downcast_ref::<String>() {
                    s.clone()
                } else {
                    "panic".to_string()
                };
                self.inner.fail(what, &msg);
                safe
            }
        }
    }

    /// Like guard but reports whether the closure panicked so callers can
    /// keep a CompletionDebt unpaid for the panic path.
    fn guard_checked<R>(&self, what: &'static str, safe: R, f: impl FnOnce() -> R) -> (R, bool) {
        let _scope = enter_current_engine(Arc::as_ptr(&self.inner));
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
            Ok(v) => (v, false),
            Err(p) => {
                let msg = if let Some(s) = p.downcast_ref::<&str>() {
                    (*s).to_string()
                } else if let Some(s) = p.downcast_ref::<String>() {
                    s.clone()
                } else {
                    "panic".to_string()
                };
                self.inner.fail(what, &msg);
                (safe, true)
            }
        }
    }

    fn parse_put_meta(meta: &str, n: usize) -> Result<Vec<PutMetaItem>, String> {
        // Deserialize directly into a typed wire struct instead of an
        // intermediate serde_json::Value tree with per-field clones.
        let arr: Vec<PutMetaWire> = serde_json::from_str(meta).map_err(|e| e.to_string())?;
        if arr.len() != n {
            return Err(format!("meta length {} != keys length {n}", arr.len()));
        }
        let mut out = Vec::with_capacity(n);
        for item in arr {
            out.push(PutMetaItem {
                key: PutMetaStr::from_text(&item.key),
                pos: item.pos,
                parent: PutMetaStr::from_text(item.parent.as_deref().unwrap_or("-")),
                class: PutMetaStr::from_text(item.class.as_deref().unwrap_or("auto")),
            });
        }
        Ok(out)
    }

    /// Legacy wrapper used by internal tests: creates its own completion debt.
    #[allow(clippy::too_many_arguments)]
    fn enqueue_get(
        &self,
        job: u64,
        slots: Vec<i32>,
        keys_blob: Vec<u8>,
        key_offsets: Vec<u32>,
        pos: Vec<u32>,
        parents_blob: Vec<u8>,
        parent_offsets: Vec<u32>,
        prio_bytes: u64,
        deadline_s: f64,
    ) -> PyResult<()> {
        let n = slots.len();
        let mut debt =
            CompletionDebt::new(self.inner.clone(), job, n, JobKind::Load, Instant::now());
        let (res, panicked) = self.guard_checked("ffi", Ok(()), || {
            self.enqueue_get_inner(
                job,
                slots,
                keys_blob,
                key_offsets,
                pos,
                parents_blob,
                parent_offsets,
                prio_bytes,
                deadline_s,
                "",
                &mut debt,
            )
        });
        if !panicked && res.is_ok() {
            debt.pay();
        }
        drop(debt);
        res
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_get_inner(
        &self,
        job: u64,
        slots: Vec<i32>,
        keys_blob: Vec<u8>,
        key_offsets: Vec<u32>,
        pos: Vec<u32>,
        parents_blob: Vec<u8>,
        parent_offsets: Vec<u32>,
        prio_bytes: u64,
        deadline_s: f64,
        req16: &str,
        debt: &mut CompletionDebt,
    ) -> PyResult<()> {
        let n = slots.len();
        {
            // AV-06 admission: closed/draining/FAILED engines still produce
            // exactly one contract completion (reads all FAIL_LOCAL) without
            // touching queues, budget or slots.
            if self.inner.closed.load(Ordering::Relaxed)
                || self.inner.draining.load(Ordering::Relaxed)
                || self.inner.exec.bits.load(Ordering::Acquire) & read_exec::EXEC_FAILED != 0
            {
                let comp = complete(
                    JobKind::Load,
                    job,
                    Instant::now(),
                    None,
                    vec![false; n],
                    vec![FAIL_LOCAL; n],
                    0,
                    false,
                    Some(Outcome::Error),
                    0,
                );
                self.inner.push_completion(comp);
                debt.pay();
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
            // DP-03: read_exec=v2 submits to the global executor directly; the
            // legacy queue stays empty.
            if self.inner.feat.read_v2 {
                let deadline = now + read_exec::duration_safe(deadline_secs, 50.0);
                let job = GetJob {
                    job_id: job,
                    req16: req16.to_string(),
                    slots,
                    keys_blob,
                    key_offsets,
                    pos,
                    parents_blob,
                    parent_offsets,
                    deadline,
                    submitted: now,
                    remaining_bytes: total_bytes,
                };
                self.inner.exec.submit(&self.inner, job);
                let _ = self.inner.read_pending_since_ms.compare_exchange(
                    0,
                    mono_now_ms().max(1),
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                );
                self.inner.notify_heartbeat.notify_one();
                debt.pay();
                return Ok(());
            }
            let mut q = self.inner.queue.lock().unwrap_or_else(|p| {
                kvs3_sync::lock::note_poison();
                p.into_inner()
            });
            if q.reads.len() + q.puts.len() >= 1024 {
                let comp = complete(
                    JobKind::Load,
                    job,
                    Instant::now(),
                    None,
                    vec![false; n],
                    vec![FAIL_LOCAL; n],
                    0,
                    false,
                    None,
                    0,
                );
                drop(q);
                self.inner.push_completion(comp);
                debt.pay();
                return Ok(());
            }
            q.reads.push(GetJob {
                job_id: job,
                req16: req16.to_string(),
                slots,
                keys_blob,
                key_offsets,
                pos,
                parents_blob,
                parent_offsets,
                deadline: now + read_exec::duration_safe(deadline_secs, 50.0),
                submitted: now,
                remaining_bytes: total_bytes,
            });
            drop(q);
            debt.pay();
            self.inner.notify_dispatcher.notify_one();
            Ok(())
        }
    }

    fn submit_put_items(
        &self,
        job: u64,
        slots: Vec<i32>,
        keys: Vec<Vec<u8>>,
        meta_items: Vec<PutMetaItem>,
        debt: &mut CompletionDebt,
    ) -> PyResult<()> {
        let n = keys.len();
        {
            if self.inner.closed.load(Ordering::Relaxed)
                || self.inner.draining.load(Ordering::Relaxed)
                || self.inner.exec.bits.load(Ordering::Acquire) & read_exec::EXEC_FAILED != 0
            {
                let comp = complete(
                    JobKind::Store,
                    job,
                    Instant::now(),
                    None,
                    vec![false; n],
                    vec![FAIL_SKIPPED; n],
                    0,
                    false,
                    Some(Outcome::Error),
                    0,
                );
                self.inner.push_completion(comp);
                self.inner.metrics.write_rows("skipped", n as u64);
                debt.pay();
                return Ok(());
            }
            let job_bytes = (n as u64).saturating_mul(self.inner.row_bytes as u64);
            let max_pending = self.inner.cfg.write_policy.max_pending_bytes;
            {
                let mut b = self.inner.budget.lock().unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                });
                if max_pending > 0 && b.inflight_write_bytes.saturating_add(job_bytes) > max_pending
                {
                    drop(b);
                    // L5 pending budget rejection is a policy skip, not a layer error.
                    let comp = complete(
                        JobKind::Store,
                        job,
                        Instant::now(),
                        None,
                        vec![false; n],
                        vec![FAIL_SKIPPED; n],
                        0,
                        false,
                        None,
                        0,
                    );
                    self.inner.push_completion(comp);
                    self.inner.metrics.write_rows("budget", n as u64);
                    debt.pay();
                    return Ok(());
                }
                b.inflight_write_bytes = b.inflight_write_bytes.saturating_add(job_bytes);
            }
            let now = Instant::now();
            let ns_id = self.inner.current_ns_id();
            let deadline = if self.inner.feat.write_partial_grant {
                // DP-14 shrinkable deadline: clamp(3 * (ahead+job bytes) / r,
                // 20 s, 120 s) with r from the current write grant (>= 50 MB/s).
                let (ahead, rate) = {
                    let b = self.inner.budget.lock().unwrap_or_else(|p| {
                        kvs3_sync::lock::note_poison();
                        p.into_inner()
                    });
                    (
                        b.inflight_write_bytes,
                        b.write_grant.unwrap_or(b.write_rate).max(50_000_000.0),
                    )
                };
                let secs =
                    (3.0 * (ahead.saturating_add(job_bytes)) as f64 / rate).clamp(20.0, 120.0);
                now + Duration::from_secs_f64(secs)
            } else {
                now + Duration::from_millis(self.inner.cfg.io.put_timeout_ms)
            };
            let mut q = self.inner.queue.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            if q.reads.len() + q.puts.len() >= 1024 {
                drop(q);
                {
                    let mut b = self.inner.budget.lock().unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    });
                    b.inflight_write_bytes = b.inflight_write_bytes.saturating_sub(job_bytes);
                }
                let comp = complete(
                    JobKind::Store,
                    job,
                    Instant::now(),
                    None,
                    vec![false; n],
                    vec![FAIL_SKIPPED; n],
                    0,
                    false,
                    None,
                    0,
                );
                self.inner.push_completion(comp);
                debt.pay();
                return Ok(());
            }
            {
                let mut p = self.inner.presence.write().unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                });
                for k in &keys {
                    p.add_pending_write_raw(k);
                }
            }
            q.puts.push_back(PutJob {
                job_id: job,
                slots,
                keys,
                meta: meta_items,
                ns_id,
                deadline,
                submitted: now,
            });
            debt.pay();
            drop(q);
            self.inner.notify_dispatcher.notify_one();
            Ok(())
        }
    }

    /// W8: enqueue scratch prefetches for a batch of keys without touching
    /// vLLM primary slots or blocking the calling Python thread. Each key is
    /// reserved as an in-flight cache entry (counted against entries/bytes)
    /// before its async HTTP GET task is spawned.
    fn submit_prefetch_batch(&self, req_id: String, items: Vec<(Vec<u8>, Vec<u8>)>) {
        let inner = &self.inner;
        let handle = inner
            .rt_handle
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .clone();
        let ns_id = inner.current_ns_id();
        let mut to_spawn: Vec<(Vec<u8>, Vec<u8>, u64, u64)> = Vec::new();
        {
            let mut c = inner.prefetch.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            let epoch = c.epoch;
            let now = Instant::now();
            for (key, parent) in items {
                inner.metrics.inc_prefetch_request();
                if handle.is_none()
                    || inner.closed.load(Ordering::Relaxed)
                    || inner.draining.load(Ordering::Relaxed)
                {
                    inner.metrics.inc_prefetch_drop();
                    continue;
                }
                // Duplicate in-flight/ready entry for the same key in the
                // current namespace is skipped without another S3 request.
                if c.has_live_key(&key, &ns_id, now) {
                    continue;
                }
                if !c.make_room(now) {
                    inner.metrics.inc_prefetch_drop();
                    continue;
                }
                c.next_token = c.next_token.wrapping_add(1);
                let token = c.next_token;
                c.insert_in_flight(key.clone(), ns_id.clone(), req_id.clone(), now, token);
                to_spawn.push((key, parent, token, epoch));
            }
        }
        let Some(handle) = handle else {
            return;
        };
        for (key, parent, token, epoch) in to_spawn {
            let inner2 = inner.clone();
            let req2 = req_id.clone();
            let ns2 = ns_id.clone();
            handle.spawn(async move {
                get::prefetch_one(inner2, key, parent, req2, ns2, token, epoch).await;
            });
        }
    }
}

#[pymethods]
impl Engine {
    #[new]
    fn new(cfg_json: &str, ns_json: &str, row_bytes: usize) -> PyResult<Self> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let cfg = EngineConfig::parse(cfg_json, row_bytes)
                .map_err(pyo3::exceptions::PyValueError::new_err)?;
            let ns = NsInfo::parse(ns_json).map_err(pyo3::exceptions::PyValueError::new_err)?;
            let mac_key = load_mac_key(&cfg).map_err(pyo3::exceptions::PyValueError::new_err)?;
            let mac_key_derived = mac_key.as_deref().map(kv_mac_key_from_secret);
            let fenced_cfg = cfg.namespace.weights_epoch.starts_with("fenced");
            let feat = Feat::resolve(&cfg.features, &cfg);
            let exec = Arc::new(ReadExec::new(&cfg, feat));
            let write_ok_at = Arc::new(AtomicU64::new(0));
            let metrics = EngineMetrics::default();
            metrics.set_write_budget_enforced(cfg.write_policy.enforce_write_budget);
            let has_temp_durability = cfg.write_policy.durability == "temp"
                || cfg
                    .write_policy
                    .durability_by_class
                    .values()
                    .any(|v| v == "temp");
            metrics.set_write_durability_temp(has_temp_durability);
            let inner = Arc::new(EngineInner {
                cfg: cfg.clone(),
                avail_lock: Mutex::new(()),
                creds_refresh: Mutex::new(CredRefreshState::default()),
                sample_rings: metrics::SampleRings::default(),
                frame_gen: AtomicU64::new(0),
                ns: RwLock::new(ns),
                row_bytes,
                presence: RwLock::new(Presence::new()),
                breaker: Mutex::new(Breaker::new_with(
                    cfg.breaker.clone(),
                    0.0,
                    !feat.endpoint_on,
                )),
                write_breaker: Mutex::new(Breaker::new_with(
                    cfg.breaker.clone(),
                    0.0,
                    !feat.endpoint_on,
                )),
                ready: AtomicBool::new(false),
                hot: AtomicU32::new(0),
                block: AtomicU32::new(0),
                write_block: AtomicU32::new(0),
                frontier: FrontierState::new(),
                boot_id: random_boot_id(),
                draining: AtomicBool::new(false),
                drain_flush_until_ms: AtomicU64::new(0),
                drain_cancel_queued: AtomicBool::new(false),
                nh_dirty: AtomicBool::new(false),
                slot_region: RwLock::new(None),
                queue: Mutex::new(QueueState {
                    reads: Vec::new(),
                    puts: VecDeque::new(),
                    active_jobs: 0,
                    active_reads: 0,
                    active_puts: 0,
                }),
                completions: Mutex::new(VecDeque::new()),
                rdma: RwLock::new(None),
                rdma_releases: Mutex::new(VecDeque::new()),
                next_release_token: AtomicU64::new(0),
                prefetch: Mutex::new(PrefetchCache::new(row_bytes)),
                rdma_degrade: Mutex::new(RdmaDegradeState::default()),
                budget: Mutex::new(Budget::new_shared(&cfg, mono_now_ms(), write_ok_at.clone())),
                control: Mutex::new(ControlState {
                    fenced: fenced_cfg,
                    mac_key,
                    mac_key_derived,
                    ..Default::default()
                }),
                metrics,
                closed: AtomicBool::new(false),
                started: AtomicBool::new(false),
                loops_started: AtomicBool::new(false),
                rt_handle: Mutex::new(None),
                notify_dispatcher: tokio::sync::Notify::new(),
                notify_job_done: tokio::sync::Notify::new(),
                notify_budget: tokio::sync::Notify::new(),
                notify_publish: tokio::sync::Notify::new(),
                notify_heartbeat: tokio::sync::Notify::new(),
                publish_mu: tokio::sync::Mutex::new(()),
                get_sem: tokio::sync::Semaphore::new(cfg.io.max_inflight_reads.max(1)),
                put_gate: PermitGate::new(cfg.io.max_inflight_puts.max(1) as u32),
                feat,
                exec,
                hb_seq: AtomicU64::new(0),
                timeline: AtomicU64::new(0),
                fork_seq: AtomicU64::new(0),
                durable_seq: AtomicU64::new(0),
                published_ring: Mutex::new(kvcat_client::ReplayRing::new()),
                read_pending_since_ms: AtomicU64::new(0),
                last_permit_ms: AtomicU64::new(0),
                last_hb_ok_ms: AtomicU64::new(0),
                catalog_unreachable: AtomicBool::new(false),
                resync_requested: AtomicBool::new(false),
                write_ok_at_ms: write_ok_at,
                last_put_cut_ms: AtomicU64::new(0),
                publish_row_mode: AtomicBool::new(false),
                loop_stop: Arc::new(AtomicBool::new(false)),
                prefault_stop: Arc::new(AtomicBool::new(false)),
                prefault_stats: Arc::new(slots::PrefaultStats::default()),
                prefault_handle: Mutex::new(None),
            });
            inner.exec.set_owner(&inner);
            register_engine(&inner);
            if let Some(level) = cfg.features.log_level.as_deref() {
                kvs3_common::obs::set_log_level(level);
            }
            Ok(Self {
                inner,
                runtime: Mutex::new(None),
                lifecycle: Lifecycle::new(),
            })
        }))
        .map_err(|p| {
            let msg = if let Some(s) = p.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = p.downcast_ref::<String>() {
                s.clone()
            } else {
                "panic creating engine".to_string()
            };
            pyo3::exceptions::PyRuntimeError::new_err(msg)
        })?
    }

    #[pyo3(signature = (region_addr, rows, region_len=None))]
    fn start(
        &self,
        py: Python<'_>,
        region_addr: usize,
        rows: usize,
        region_len: Option<usize>,
    ) -> PyResult<()> {
        let inner = self.inner.clone();
        if rows == 0 {
            return Err(pyo3::exceptions::PyValueError::new_err("rows must be > 0"));
        }
        if let Some(len) = region_len {
            let need = rows.saturating_mul(inner.row_bytes);
            if need > len {
                return Err(pyo3::exceptions::PyValueError::new_err(format!(
                    "region too small: rows*row_bytes={need} > len={len}"
                )));
            }
        }
        let spec = RegionSpec {
            addr: region_addr,
            rows,
            len: region_len,
        };
        let runtime_res: Result<(), (bool, String)> = py.allow_threads(|| {
            match self.lifecycle.enter_start(&spec) {
                EnterStart::AlreadySame => return Ok(()),
                EnterStart::Conflict => {
                    return Err((
                        true,
                        "engine already started with another region".to_string(),
                    ))
                }
                EnterStart::Closed => return Err((false, "engine closed".to_string())),
                EnterStart::Run => {}
            }
            // Drop guard: a panic inside startup must reset Starting to
            // Created/notify waiters instead of wedging all later calls.
            let mut start_guard = StartFinish {
                life: &self.lifecycle,
                ok: false,
            };
            let inner2 = inner.clone();
            let res: Result<(), String> =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if inner2.closed.load(Ordering::SeqCst) {
                        return Err("engine closed".to_string());
                    }
                    // SAFETY: region_addr/rows are validated by the caller and owned by
                    // vLLM for the engine lifetime.
                    let region = Arc::new(unsafe {
                        SlotRegion::new(region_addr as *mut u8, rows, inner.row_bytes)
                    });
                    let mut rt_builder = tokio::runtime::Builder::new_multi_thread();
                    rt_builder
                        .worker_threads(inner.cfg.io.threads.max(1))
                        .enable_all()
                        .thread_name("kvs3-io");
                    let mut bound_cpus: Option<Vec<usize>> = None;
                    if let Some(spec) = &inner.cfg.io.cpu_list {
                        if let Ok(cpus) = numa::parse_cpu_list(spec) {
                            bound_cpus = Some(cpus);
                        }
                    } else if inner.feat.cpu_auto_numa {
                        // DP-12: choose NIC node unless slot pages say otherwise.
                        if let Some(ep) = inner.cfg.endpoints.first() {
                            let host = ep
                                .trim_start_matches("http://")
                                .trim_end_matches('/')
                                .to_string();
                            if let Ok(addrs) = std::net::ToSocketAddrs::to_socket_addrs(&host) {
                                if let Some(sa) = addrs.into_iter().next() {
                                    if let Some(cpus) =
                                        numa::auto_cpus(sa, &region, inner.cfg.io.threads.max(1))
                                    {
                                        crate::logging::log_raw(format!(
                                            "kvs3-engine: event=cpu_binding cpus={:?}",
                                            cpus
                                        ));
                                        bound_cpus = Some(cpus);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(cpus) = bound_cpus {
                        let cpus = Arc::new(cpus);
                        rt_builder.on_thread_start(move || {
                            // bind_current_thread logs and counts failures itself.
                            let _ = numa::bind_current_thread(&cpus);
                        });
                    }
                    let rt = rt_builder.build().map_err(|e| e.to_string())?;
                    let handle = rt.handle().clone();
                    *inner.rt_handle.lock().unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    }) = Some(handle.clone());
                    let region_bytes = rows.saturating_mul(inner.row_bytes);
                    if inner.cfg.rdma.resolved_mode != crate::config::TransportMode::Http {
                        match rdma::create_transport(&inner.cfg, region_addr, region_bytes) {
                            Some(t) => inner.set_rdma_transport(t),
                            None => {
                                if inner.cfg.rdma.require {
                                    *inner.rt_handle.lock().unwrap_or_else(|e| {
                                        kvs3_sync::lock::note_poison();
                                        e.into_inner()
                                    }) = None;
                                    rt.shutdown_background();
                                    return Err(
                                    "rdma.require=true but RDMA transport initialization failed"
                                        .to_string(),
                                );
                                }
                            }
                        }
                    }
                    // Run the synchronous startup probe failure path BEFORE spawning
                    // executor lanes/prefault/dispatcher so a failed start has no
                    // background state to leak or race (AV06-E5).
                    let probe_fail = inner.cfg.startup_probe == "fail";
                    if probe_fail {
                        if let Err(e) = handle.block_on(initial_init(&inner)) {
                            *inner.rt_handle.lock().unwrap_or_else(|e| {
                                kvs3_sync::lock::note_poison();
                                e.into_inner()
                            }) = None;
                            inner.clear_rdma_transport();
                            rt.shutdown_timeout(Duration::from_millis(200));
                            return Err(e);
                        }
                    }
                    inner.exec.slots.configure(rows);
                    *inner.slot_region.write().unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    }) = Some(region.clone());
                    if inner.feat.read_v2 {
                        read_exec::spawn_executor(&inner);
                    }
                    if inner.feat.prefault {
                        inner.prefault_stop.store(false, Ordering::SeqCst);
                        // Reset stats for this start.
                        let st = inner.prefault_stats.clone();
                        st.done.store(0, Ordering::Relaxed);
                        st.failed.store(0, Ordering::Relaxed);
                        st.forced.store(0, Ordering::Relaxed);
                        st.total.store(0, Ordering::Relaxed);
                        let h =
                            slots::spawn_prefault(region.clone(), inner.prefault_stop.clone(), st)?;
                        *inner.prefault_handle.lock().unwrap_or_else(|e| {
                            kvs3_sync::lock::note_poison();
                            e.into_inner()
                        }) = Some(h);
                    }
                    {
                        let d_inner = inner.clone();
                        let g_inner = inner.clone();
                        let stop = inner.loop_stop.clone();
                        kvs3_common::supervise::supervise(
                            &handle,
                            "dispatcher_loop",
                            8,
                            stop,
                            move |name| g_inner.fail("loop_give_up", name),
                            move || {
                                let d_inner = d_inner.clone();
                                async move { dispatcher_loop(d_inner).await }
                            },
                        );
                    }
                    if probe_fail {
                        spawn_loops(&inner);
                    } else {
                        let bi = inner.clone();
                        let g_inner = inner.clone();
                        let stop = inner.loop_stop.clone();
                        kvs3_common::supervise::supervise(
                            &handle,
                            "background_init",
                            10,
                            stop,
                            move |name| g_inner.fail("loop_give_up", name),
                            move || {
                                let bi = bi.clone();
                                async move {
                                    let stop = bi.loop_stop.clone();
                                    background_init(bi.clone()).await;
                                    // background_init returns after a successful
                                    // init; wait for shutdown so supervise() does
                                    // not start a second init pass.
                                    while !stop.load(Ordering::Relaxed) {
                                        tokio::time::sleep(Duration::from_millis(100)).await;
                                    }
                                }
                            },
                        );
                    }
                    *self.runtime.lock().unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    }) = Some(rt);
                    inner.started.store(true, Ordering::SeqCst);
                    Ok(())
                }))
                .unwrap_or_else(|_| Err("panic during engine start".to_string()));
            if res.is_err() {
                // Undo partial startup state so a later start can retry.
                inner.prefault_stop.store(true, Ordering::SeqCst);
                if let Some(h) = inner
                    .prefault_handle
                    .lock()
                    .unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    })
                    .take()
                {
                    let _ = h.join();
                }
                *inner.rt_handle.lock().unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                }) = None;
                *inner.slot_region.write().unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                }) = None;
                inner.clear_rdma_transport();
                inner.ready.store(false, Ordering::Release);
                inner.exec.slots.configure(0);
                inner.exec.bits.store(0, Ordering::SeqCst);
                inner.open_work_reset();
                inner.started.store(false, Ordering::SeqCst);
                *self.runtime.lock().unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                }) = None;
            }
            start_guard.ok = res.is_ok();
            res.map_err(|e| (false, e))
        });
        runtime_res.map_err(|(value_err, msg)| {
            if value_err {
                pyo3::exceptions::PyValueError::new_err(msg)
            } else {
                pyo3::exceptions::PyRuntimeError::new_err(msg)
            }
        })
    }

    fn read_ready(&self) -> bool {
        self.guard("ffi", false, || self.inner.is_read_ready())
    }

    fn write_ready(&self) -> bool {
        self.guard("ffi", false, || self.inner.is_write_ready())
    }

    fn maybe_present(&self, key: &[u8]) -> bool {
        self.guard("ffi", false, || {
            self.inner
                .presence
                .read()
                .unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                })
                .maybe_present_raw(key, mono_now_ms())
        })
    }

    fn maybe_present_for_write(&self, key: &[u8]) -> bool {
        self.guard("ffi", false, || {
            self.inner
                .presence
                .read()
                .unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                })
                .maybe_present_for_write_raw(key, mono_now_ms())
        })
    }

    fn is_absent(&self, key: &[u8]) -> bool {
        self.guard("ffi", false, || {
            self.inner
                .presence
                .read()
                .unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                })
                .is_absent_raw(key, mono_now_ms())
        })
    }

    /// Single-key lookup probe returning bit flags:
    /// bit0 = maybe_present, bit1 = is_absent, bit2 = in_cooldown,
    /// bit3 = tentative claim (present/absent/cooldown take priority).
    /// Uses a stack key id and one presence read lock (zero allocations).
    fn lookup_probe(&self, key: &[u8]) -> u32 {
        self.guard("ffi", 0, || {
            let now = mono_now_ms();
            let p = self.inner.presence.read().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            let mut flags = 0u32;
            if p.maybe_present_raw(key, now) {
                flags |= 1;
            }
            if p.is_absent_raw(key, now) {
                flags |= 2;
            }
            if p.in_cooldown_raw(key, now) {
                flags |= 4;
            }
            if p.is_tentative_raw(key, now) {
                flags |= 8;
            }
            flags
        })
    }

    /// Batch zero-copy presence query: keys is a concatenated bytes blob and
    /// offsets has n+1 monotonic offsets with offsets[n] == keys.len().
    fn present_flags_packed<'py>(
        &self,
        py: Python<'py>,
        keys: &Bound<'_, PyBytes>,
        offsets: Vec<u32>,
    ) -> PyResult<Bound<'py, PyBytes>> {
        self.guard("ffi", Ok(PyBytes::new(py, &[])), || {
            let blob = keys.as_bytes();
            let now = mono_now_ms();
            let p = self.inner.presence.read().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            let out = packed_present_flags(&p, blob, &offsets, now, false)
                .map_err(pyo3::exceptions::PyValueError::new_err)?;
            drop(p);
            Ok(PyBytes::new(py, &out))
        })
    }

    fn maybe_present_for_write_packed<'py>(
        &self,
        py: Python<'py>,
        keys: &Bound<'_, PyBytes>,
        offsets: Vec<u32>,
    ) -> PyResult<Bound<'py, PyBytes>> {
        self.guard("ffi", Ok(PyBytes::new(py, &[])), || {
            let blob = keys.as_bytes();
            let now = mono_now_ms();
            let p = self.inner.presence.read().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            let out = packed_present_flags(&p, blob, &offsets, now, true)
                .map_err(pyo3::exceptions::PyValueError::new_err)?;
            drop(p);
            Ok(PyBytes::new(py, &out))
        })
    }

    fn is_absent_packed<'py>(
        &self,
        py: Python<'py>,
        keys: &Bound<'_, PyBytes>,
        offsets: Vec<u32>,
    ) -> PyResult<Bound<'py, PyBytes>> {
        self.guard("ffi", Ok(PyBytes::new(py, &[])), || {
            let blob = keys.as_bytes();
            let now = mono_now_ms();
            let p = self.inner.presence.read().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            let out = packed_absent_flags(&p, blob, &offsets, now)
                .map_err(pyo3::exceptions::PyValueError::new_err)?;
            drop(p);
            Ok(PyBytes::new(py, &out))
        })
    }

    /// Single-FFI admission probe (DP-08/§3.3). Returns
    /// (contiguous rows from start, bytes ahead, b_admit, flags).
    fn admission_probe(
        &self,
        blob: &Bound<'_, PyBytes>,
        offsets: &Bound<'_, PyBytes>,
        start: usize,
    ) -> PyResult<(usize, u64, f64, u32)> {
        self.guard("ffi", Ok((0, 0, 0.0, 0)), || {
            let keys = packed_keys_from_bytes(blob.as_bytes(), offsets.as_bytes())
                .map_err(pyo3::exceptions::PyValueError::new_err)?;
            let mut fl = self.inner.ready_flags();
            if fl & 1 == 0 || start >= keys.len() {
                return Ok((0, 0, 0.0, fl));
            }
            let now = mono_now_ms();
            let (rows, tentative) = {
                let p = self.inner.presence.read().unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                });
                p.run_from_raw(&keys[start..], now)
            };
            let ahead = self
                .inner
                .exec
                .bytes_ahead(rows as f64 * self.inner.row_bytes as f64);
            let (b, f) = self.inner.admit_rate(now);
            fl |= f | ((tentative as u32) << 1);
            Ok((rows, ahead, b, fl))
        })
    }

    /// Tentative wait probe (DP-10/§3.3): contiguous present-or-writing rows
    /// from start and max remaining ETA (ms, -1 when unknown).
    fn tentative_probe(
        &self,
        blob: &Bound<'_, PyBytes>,
        offsets: &Bound<'_, PyBytes>,
        start: usize,
    ) -> PyResult<(usize, i64)> {
        self.guard("ffi", Ok((0, -1)), || {
            let keys = packed_keys_from_bytes(blob.as_bytes(), offsets.as_bytes())
                .map_err(pyo3::exceptions::PyValueError::new_err)?;
            if start >= keys.len() {
                return Ok((0, -1));
            }
            let now = mono_now_ms();
            let p = self.inner.presence.read().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            let (rows, eta) = p.tentative_run_from_raw(&keys, start, now);
            Ok((rows, eta.unwrap_or(-1)))
        })
    }

    /// Structured log entry from Python (EN-22); preserves structured kv.
    #[pyo3(signature = (event, level = "info", msg = "", req16 = "", kv = None))]
    fn log_event(
        &self,
        event: &str,
        level: &str,
        msg: &str,
        req16: &str,
        kv: Option<&Bound<'_, PyAny>>,
    ) {
        self.guard("ffi", (), || {
            log_event_with_kv(event, level, msg, req16, kv);
        })
    }

    fn contiguous_present_packed(
        &self,
        keys: &Bound<'_, PyBytes>,
        offsets: Vec<u32>,
        start: usize,
    ) -> PyResult<usize> {
        self.guard("ffi", Ok(0), || {
            let blob = keys.as_bytes();
            let now = mono_now_ms();
            let p = self.inner.presence.read().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            let count = packed_contiguous_present(&p, blob, &offsets, start, now)
                .map_err(pyo3::exceptions::PyValueError::new_err)?;
            Ok(count)
        })
    }

    fn mark_absent_packed(
        &self,
        _py: Python<'_>,
        keys: &Bound<'_, PyBytes>,
        offsets: Vec<u32>,
    ) -> PyResult<()> {
        self.guard("ffi", Ok(()), || {
            let blob = keys.as_bytes();
            let n = validate_packed_offsets(blob.len(), &offsets)
                .map_err(pyo3::exceptions::PyValueError::new_err)?;
            for i in 0..n {
                let seg = &blob[offsets[i] as usize..offsets[i + 1] as usize];
                self.inner.mark_absent_raw_key(seg, "404", false);
            }
            Ok(())
        })
    }

    fn note_frontier_packed(
        &self,
        keys: &Bound<'_, PyBytes>,
        offsets: Vec<u32>,
        req_tag: &str,
    ) -> PyResult<()> {
        self.guard("ffi", Ok(()), || {
            let blob = keys.as_bytes();
            let n = validate_packed_offsets(blob.len(), &offsets)
                .map_err(pyo3::exceptions::PyValueError::new_err)?;
            for i in 0..n {
                let seg = &blob[offsets[i] as usize..offsets[i + 1] as usize];
                self.inner.note_frontier_raw(seg, req_tag);
            }
            Ok(())
        })
    }

    fn contiguous_present(&self, keys: Vec<Vec<u8>>, start: usize) -> usize {
        self.guard("ffi", 0, || {
            let now = mono_now_ms();
            let p = self.inner.presence.read().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            let mut count = 0;
            for k in keys.iter().skip(start) {
                if !p.maybe_present_raw(k, now) {
                    break;
                }
                count += 1;
            }
            count
        })
    }

    fn inflight_read_bytes(&self) -> u64 {
        self.guard("ffi", 0, || {
            self.inner
                .budget
                .lock()
                .unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                })
                .inflight_read_bytes
        })
    }

    fn inflight_write_bytes(&self) -> u64 {
        self.guard("ffi", 0, || {
            self.inner
                .budget
                .lock()
                .unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                })
                .inflight_write_bytes
        })
    }

    fn b_share_bytes_per_s(&self) -> f64 {
        self.guard("ffi", 0.0, || {
            self.inner
                .budget
                .lock()
                .unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                })
                .b_share()
        })
    }

    fn try_take_write_bytes(&self, bytes: u64) -> bool {
        self.guard("ffi", false, || self.inner.try_take_write_bytes(bytes))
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
        let mut debt =
            CompletionDebt::new(self.inner.clone(), job, n, JobKind::Load, Instant::now());
        let (res, panicked) = self.guard_checked("ffi", Ok(()), || {
            let (keys_blob, key_offsets) = pack_keys(keys);
            let parents_full = if parents.len() == n {
                parents
            } else {
                let mut v = Vec::with_capacity(n);
                for i in 0..n {
                    v.push(parents.get(i).cloned().unwrap_or_default());
                }
                v
            };
            let (parents_blob, parent_offsets) = pack_keys(parents_full);
            let pos_full = if pos.len() == n {
                pos
            } else {
                let mut v = Vec::with_capacity(n);
                for i in 0..n {
                    v.push(pos.get(i).copied().unwrap_or(0));
                }
                v
            };
            self.enqueue_get_inner(
                job,
                slots,
                keys_blob,
                key_offsets,
                pos_full,
                parents_blob,
                parent_offsets,
                prio_bytes,
                deadline_s,
                "",
                &mut debt,
            )
        });
        if !panicked {
            debt.pay();
        }
        drop(debt);
        res
    }

    #[allow(clippy::too_many_arguments)]
    #[pyo3(signature = (job, slots, keys_blob, keys_offsets, pos, parents_blob, parents_offsets, prio_bytes, deadline_s, req16 = ""))]
    fn submit_get_packed(
        &self,
        job: u64,
        slots: Vec<i32>,
        keys_blob: &Bound<'_, PyBytes>,
        keys_offsets: Vec<u32>,
        pos: Vec<u32>,
        parents_blob: &Bound<'_, PyBytes>,
        parents_offsets: Vec<u32>,
        prio_bytes: u64,
        deadline_s: f64,
        req16: &str,
    ) -> PyResult<()> {
        let kb = keys_blob.as_bytes();
        let pb = parents_blob.as_bytes();
        validate_get_packed_layout(
            slots.len(),
            pos.len(),
            kb.len(),
            &keys_offsets,
            pb.len(),
            &parents_offsets,
        )
        .map_err(pyo3::exceptions::PyValueError::new_err)?;
        let n = slots.len();
        let mut debt =
            CompletionDebt::new(self.inner.clone(), job, n, JobKind::Load, Instant::now());
        let (res, panicked) = self.guard_checked("ffi", Ok(()), || {
            self.enqueue_get_inner(
                job,
                slots,
                kb.to_vec(),
                keys_offsets,
                pos,
                pb.to_vec(),
                parents_offsets,
                prio_bytes,
                deadline_s,
                req16,
                &mut debt,
            )
        });
        if !panicked {
            debt.pay();
        }
        drop(debt);
        res
    }

    /// W8 scratch prefetch: warm the engine-side prefetch cache for packed
    /// keys/parents without writing any vLLM primary slot memory.
    fn submit_prefetch(
        &self,
        req_id: String,
        keys_blob: &Bound<'_, PyBytes>,
        keys_offsets: Vec<u32>,
        parents_blob: &Bound<'_, PyBytes>,
        parents_offsets: Vec<u32>,
    ) -> PyResult<()> {
        self.guard("ffi", Ok(()), || {
            let kb = keys_blob.as_bytes();
            let pb = parents_blob.as_bytes();
            let nk = validate_packed_offsets(kb.len(), &keys_offsets)
                .map_err(pyo3::exceptions::PyValueError::new_err)?;
            let np = validate_packed_offsets(pb.len(), &parents_offsets)
                .map_err(pyo3::exceptions::PyValueError::new_err)?;
            if np > nk {
                return Err(pyo3::exceptions::PyValueError::new_err(format!(
                    "parents length {np} > keys length {nk}"
                )));
            }
            let mut items = Vec::with_capacity(nk);
            for i in 0..nk {
                let key = kb[keys_offsets[i] as usize..keys_offsets[i + 1] as usize].to_vec();
                let parent = if i < np {
                    pb[parents_offsets[i] as usize..parents_offsets[i + 1] as usize].to_vec()
                } else {
                    Vec::new()
                };
                items.push((key, parent));
            }
            self.submit_prefetch_batch(req_id, items);
            Ok(())
        })
    }

    /// W8 best-effort cleanup for finished requests: drop any in-flight or
    /// ready prefetch entries tagged with req_id.
    fn clear_prefetch(&self, req_id: String) {
        self.guard("ffi", (), || {
            self.inner
                .prefetch
                .lock()
                .unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                })
                .clear_req(&req_id);
        })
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
        let mut debt =
            CompletionDebt::new(self.inner.clone(), job, n, JobKind::Store, Instant::now());
        let (res, panicked) = self.guard_checked("ffi", Ok(()), || {
            self.submit_put_items(job, slots, keys, meta_items, &mut debt)
        });
        if !panicked {
            debt.pay();
        }
        drop(debt);
        res
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_put_typed(
        &self,
        job: u64,
        slots: Vec<i32>,
        keys: &Bound<'_, PyAny>,
        pos: Vec<u32>,
        parents: &Bound<'_, PyAny>,
        class: &str,
    ) -> PyResult<()> {
        let n = keys.len()?;
        let parents_len = parents.len()?;
        validate_typed_put_lengths(slots.len(), pos.len(), parents_len, n)
            .map_err(pyo3::exceptions::PyValueError::new_err)?;
        let mut meta_items = Vec::with_capacity(n);
        let mut keys_owned: Vec<Vec<u8>> = Vec::with_capacity(n);
        for (i, item_pos) in pos.iter().copied().enumerate() {
            let key_obj = keys.get_item(i)?;
            let key = key_obj.downcast::<PyBytes>().map_err(|_| {
                pyo3::exceptions::PyTypeError::new_err(format!("keys[{i}] must be bytes"))
            })?;
            let parent_obj = parents.get_item(i)?;
            let parent = parent_obj.downcast::<PyBytes>().map_err(|_| {
                pyo3::exceptions::PyTypeError::new_err(format!("parents[{i}] must be bytes"))
            })?;
            let key_bytes = key.as_bytes();
            meta_items.push(
                typed_put_meta_item(i, key_bytes, item_pos, parent.as_bytes(), class)
                    .map_err(pyo3::exceptions::PyValueError::new_err)?,
            );
            keys_owned.push(key_bytes.to_vec());
        }
        let mut debt =
            CompletionDebt::new(self.inner.clone(), job, n, JobKind::Store, Instant::now());
        let (res, panicked) = self.guard_checked("ffi", Ok(()), || {
            self.submit_put_items(job, slots, keys_owned, meta_items, &mut debt)
        });
        if !panicked {
            debt.pay();
        }
        drop(debt);
        res
    }

    fn poll(&self) -> Vec<Completion> {
        // Drain raw completions, then convert under catch_unwind: if a
        // conversion panics, restore every not-yet-returned completion so no
        // job completion is lost (AV-06).
        let mut pending: VecDeque<CompletionData> = {
            let mut q = self.inner.completions.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            q.drain(..).collect()
        };
        let mut out = Vec::with_capacity(pending.len());
        while let Some(item) = pending.pop_front() {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                Completion::from(item.clone())
            })) {
                Ok(c) => out.push(c),
                Err(_) => {
                    self.inner.fail("ffi", "poll conversion panic");
                    pending.push_front(item);
                    let mut q = self.inner.completions.lock().unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    });
                    while let Some(rest) = pending.pop_back() {
                        q.push_front(rest);
                    }
                    break;
                }
            }
        }
        out
    }

    fn released_tokens(&self) -> Vec<u64> {
        self.guard("ffi", Vec::new(), || self.inner.take_ready_rdma_releases())
    }

    fn mark_absent(&self, keys: Vec<Vec<u8>>) {
        self.guard("ffi", (), || {
            for key in &keys {
                self.inner.mark_absent_raw_key(key, "404", false);
            }
        })
    }

    fn verify_nonehash(&self, nh: &[u8]) {
        self.guard("ffi", (), || {
        if nh.is_empty() {
            self.inner.set_block_bit(BLOCK_NONE_HASH, true);
            return;
        }
        let fp = sha256_hex(nh);
        let ns = self.inner.ns.write().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        match ns.none_hash_fp() {
            Some(existing) => {
                if existing != fp {
                    // R2-06: mismatch keeps the NONE_HASH bit only, warns and
                    // exports a gauge; existing fp is never overwritten.
                    self.inner.set_block_bit(BLOCK_NONE_HASH, true);
                    let mut ctrl = self.inner.control.lock().unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    });
                    if !ctrl.none_hash_mismatch {
                        ctrl.none_hash_mismatch = true;
                        self.inner.metrics.verify_fail("none_hash_mismatch");
                        crate::logging::log_raw(format!(
                            "kvs3-engine: WARNING none_hash mismatch for ns {} (kept blocked; existing fp != new fp)",
                            ns.ns_id
                        ));
                    }
                } else {
                    {
                        let mut ctrl = self.inner.control.lock().unwrap_or_else(|e| {
                            kvs3_sync::lock::note_poison();
                            e.into_inner()
                        });
                        ctrl.none_hash_mismatch = false;
                    }
                    self.inner.set_block_bit(BLOCK_NONE_HASH, false);
                }
            }
            None => {
                drop(ns);
                let mut ns = self.inner.ns.write().unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                });
                ns.set_none_hash_fp(&fp);
                self.inner.nh_dirty.store(true, Ordering::SeqCst);
            }
        }
        })
    }

    fn note_frontier(&self, keys: Vec<Vec<u8>>, req_tag: &str) {
        self.guard("ffi", (), || {
            for key in &keys {
                self.inner.note_frontier_raw(key, req_tag);
            }
        })
    }

    fn frontier_count(&self, key: &[u8]) -> u32 {
        self.guard("ffi", 0, || match frontier::raw36(key) {
            Some(raw) => self.inner.frontier.count(&raw),
            None => 0,
        })
    }

    /// CS-01 / AV-01 reason bitmap setter from Python. Only the weight and
    /// fenced names are exposed; anything else is a ValueError.
    fn set_block(&self, name: &str, on: bool) -> PyResult<()> {
        self.guard("ffi", Ok(()), || {
            let bit = match name {
                "weights_unverified" => BLOCK_WEIGHTS_UNVERIFIED,
                "weights_mismatch" => BLOCK_WEIGHTS_MISMATCH,
                "fenced" => BLOCK_FENCED,
                _ => {
                    return Err(pyo3::exceptions::PyValueError::new_err(format!(
                        "unknown block name: {name}"
                    )))
                }
            };
            self.inner.set_block_bit(bit, on);
            Ok(())
        })
    }

    #[pyo3(signature = (cancel_queued, flush_ms = 0))]
    fn drain(&self, py: Python<'_>, cancel_queued: bool, flush_ms: u64) {
        let inner = self.inner.clone();
        self.guard("ffi", (), || py.allow_threads(move || {
            inner.draining.store(true, Ordering::SeqCst);
            inner.drain_cancel_queued.store(cancel_queued, Ordering::SeqCst);
            let flush_ms = flush_ms.min(60_000);
            let flush_until = if flush_ms > 0 {
                mono_now_ms().saturating_add(flush_ms)
            } else {
                0
            };
            inner.drain_flush_until_ms.store(flush_until, Ordering::SeqCst);
            inner.exec.set_bit(read_exec::EXEC_DRAIN);
            inner.clear_prefetch_cache();
            if cancel_queued {
                fail_queued_reads(&inner, FAIL_LOCAL);
                if inner.feat.read_v2 {
                    // DRAIN prevents new rows; cancel_queued also marks
                    // in-flight jobs to stop issuing and finish what is sent.
                    inner.exec.end_all(&inner, read_exec::End::Drain, false);
                }
                if flush_ms == 0 {
                    // No flush window: cancel queued PUTs immediately.
                    fail_queued_puts(&inner, FAIL_SKIPPED);
                }
            }
            // Wait until every active job has finished or cancelled and queued
            // work has either drained or hit the flush deadline. During the
            // flush window queued/active PUTs continue and pending publishes
            // are flushed so buffered rows survive drain (CS-08).
            let handle = inner.rt_handle.lock().unwrap_or_else(|e| { kvs3_sync::lock::note_poison(); e.into_inner() }).clone();
            if let Some(handle) = handle {
                handle.block_on(async {
                    let mut last_log = Instant::now();
                    let mut cancelled_after_flush = false;
                    loop {
                        let now_ms = mono_now_ms();
                        let flush_active = flush_until != 0 && now_ms < flush_until;
                        if cancel_queued && !flush_active && !cancelled_after_flush {
                            cancelled_after_flush = true;
                            fail_queued_reads(&inner, FAIL_LOCAL);
                            fail_queued_puts(&inner, FAIL_SKIPPED);
                            if inner.feat.read_v2 {
                                inner.exec.end_all(&inner, read_exec::End::Drain, false);
                            }
                            inner.notify_dispatcher.notify_one();
                        }
                        let (qa, qlen, pending) = {
                            let q = inner.queue.lock().unwrap_or_else(|e| {
                                kvs3_sync::lock::note_poison();
                                e.into_inner()
                            });
                            let c = inner.control.lock().unwrap_or_else(|e| {
                                kvs3_sync::lock::note_poison();
                                e.into_inner()
                            });
                            (
                                q.active_jobs,
                                q.reads.len() + q.puts.len(),
                                c.pending_publishes.len() + c.pending_releases.len(),
                            )
                        };
                        let ea = inner.exec.active();
                        let jobs_done = qa == 0 && qlen == 0 && ea == 0;
                        if jobs_done && pending == 0 {
                            break;
                        }
                        if jobs_done && (flush_until == 0 || !flush_active) {
                            // Publish/release queue still pending after jobs
                            // drained: flush within the remaining window, then
                            // leave leftovers to publish_loop/close.
                            break;
                        }
                        if flush_active && pending > 0 {
                            let _ = flush_pending_publishes(&inner).await;
                        }
                        if last_log.elapsed() >= Duration::from_secs(1) {
                            crate::logging::log_raw(format!(
                                "kvs3-engine: drain waiting for {qa} active job(s) + {ea} read job(s) + {qlen} queued + {pending} pending publish(es)"
                            ));
                            last_log = Instant::now();
                        }
                        let _ = tokio::time::timeout(
                            Duration::from_millis(20),
                            inner.notify_job_done.notified(),
                        )
                        .await;
                    }
                    // Flush any remaining publishes/releases within the leftover
                    // flush budget (bounded by flush_ms).
                    if flush_until != 0 {
                        let rem_ms = flush_until.saturating_sub(mono_now_ms());
                        if rem_ms > 0 {
                            flush_pending_until_empty_or(
                                &inner,
                                Duration::from_millis(rem_ms),
                            )
                            .await;
                        }
                    }
                });
            }
            inner.drain_flush_until_ms.store(0, Ordering::SeqCst);
            inner.drain_cancel_queued.store(false, Ordering::SeqCst);
            inner.exec.clear_bit(read_exec::EXEC_DRAIN);
            inner.draining.store(false, Ordering::SeqCst);
            inner.refresh_hot();
        }));
    }

    fn await_releases(&self, py: Python<'_>) {
        self.guard("ffi", (), || {
            let inner = self.inner.clone();
            py.allow_threads(move || {
                inner.await_rdma_releases();
            });
        });
    }

    /// CS-05 fenced drain entry: increments drain_no, clears verified and
    /// epoch observation, fences and wakes the heartbeat loop. Returns the
    /// new drain_no. Legacy engines without a version file emulate fence().
    fn fence_drain(&self) -> u64 {
        self.guard("ffi", 0, || {
            let active = cs05_active(&self.inner);
            let n = {
                let mut c = self.inner.control.lock().unwrap_or_else(|p| {
                    kvs3_sync::lock::note_poison();
                    p.into_inner()
                });
                c.drain_counter = c.drain_counter.saturating_add(1);
                if active {
                    c.weights_verified = None;
                    c.weights_epoch_obs = None;
                    c.weights_state = 5;
                    c.fenced = true;
                    self.inner.set_block_bit(BLOCK_FENCED, true);
                } else {
                    c.fenced = true;
                    c.drained_for = Some((c.observed_epoch, c.observed_generation.clone()));
                }
                c.drain_counter
            };
            self.inner.refresh_hot();
            if active {
                self.inner.notify_heartbeat.notify_one();
            }
            n
        })
    }

    /// CS-05 verifier poll. Releases the GIL around version-file I/O, applies
    /// the file state and runs one fence_tick. Returns
    /// `(state, nonce, (drain_no, file_no) | None)`.
    #[pyo3(signature = (sig = None))]
    fn fp_request(
        &self,
        py: Python<'_>,
        sig: Option<&Bound<'_, PyBytes>>,
    ) -> PyResult<FpRequestTuple> {
        let sig_bytes = sig.map(|b| b.as_bytes().to_vec());
        self.guard("ffi", Ok((Some(0), String::new(), None)), || {
            let inner = self.inner.clone();
            py.allow_threads(move || -> PyResult<FpRequestTuple> {
                if cs05_active(&inner) {
                    let path = weights_version_path(&inner).unwrap_or_default();
                    let parsed = fence::read_version_file(&path);
                    let (state, pair) = cs05_apply_file(&inner, &parsed, sig_bytes.as_deref());
                    let nonce = parsed.nonce.clone();
                    if !nonce.is_empty() && matches!(state, 1 | 2 | 5 | 6) {
                        write_weights_ack(&path, &inner.cfg.instance_id, &nonce, state);
                    }
                    Ok((Some(state), nonce, pair))
                } else {
                    let (state, pair) = {
                        let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
                            kvs3_sync::lock::note_poison();
                            e.into_inner()
                        });
                        legacy_weights_eval(&inner, &mut ctrl)
                    };
                    inner.refresh_hot();
                    Ok((Some(state), String::new(), pair))
                }
            })
        })
    }

    /// CS-05 verifier result submit: re-reads the version file outside the
    /// GIL, discards stale (drain_no, file_no) pairs, otherwise stores the
    /// verified fingerprint and runs fence_tick.
    #[pyo3(signature = (drain_no, file_no, fp, sig = None))]
    fn submit_weights_fp(
        &self,
        py: Python<'_>,
        drain_no: u64,
        file_no: u64,
        fp: &str,
        sig: Option<&Bound<'_, PyBytes>>,
    ) -> PyResult<()> {
        let sig_bytes = sig.map(|b| b.as_bytes().to_vec());
        let fp_owned = fp.to_string();
        self.guard("ffi", Ok(()), || {
            let inner = self.inner.clone();
            let fp = fp_owned;
            py.allow_threads(move || -> PyResult<()> {
                if cs05_active(&inner) {
                    let path = weights_version_path(&inner).unwrap_or_default();
                    let parsed = fence::read_version_file(&path);
                    let (state, pair, switch) = {
                        let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
                            kvs3_sync::lock::note_poison();
                            e.into_inner()
                        });
                        update_weights_file_locked(&mut ctrl, &parsed, sig_bytes.as_deref());
                        if file_no == ctrl.weights_file_no && drain_no == ctrl.drain_counter {
                            ctrl.weights_verified = Some(fence::Verified {
                                drain_no,
                                file_no,
                                fp: fp.clone(),
                            });
                        }
                        fence_tick_locked(&inner, &mut ctrl, &parsed.state)
                    };
                    cs05_finish_tick(&inner, state, pair, switch);
                    inner.notify_heartbeat.notify_one();
                } else {
                    let (state, pair) = {
                        let mut ctrl = inner.control.lock().unwrap_or_else(|e| {
                            kvs3_sync::lock::note_poison();
                            e.into_inner()
                        });
                        if let Some(s) = sig_bytes.as_deref() {
                            ctrl.weights_last_sig = Some(s.to_vec());
                            if ctrl.weights_baseline_sig.is_none() {
                                ctrl.weights_baseline_sig = Some(s.to_vec());
                            }
                        }
                        if file_no == ctrl.weights_file_no && drain_no == ctrl.drain_counter {
                            ctrl.weights_verified = Some(fence::Verified {
                                drain_no,
                                file_no,
                                fp: fp.clone(),
                            });
                        }
                        legacy_weights_eval(&inner, &mut ctrl)
                    };
                    inner.refresh_hot();
                    if state == 0 {
                        inner.notify_dispatcher.notify_one();
                        inner.notify_publish.notify_one();
                    }
                    let _ = pair;
                }
                Ok(())
            })
        })
    }

    /// Called after drain when weights_epoch=fenced. Records the epoch/gen
    /// observed at fence time; switching only happens when a newer epoch is
    /// observed later (not sticky) — R2-28. Compatible with the existing
    /// Python drain_jobs() call order.
    fn fence(&self) {
        self.guard("ffi", (), || {
            {
                let mut c = self.inner.control.lock().unwrap_or_else(|p| {
                    kvs3_sync::lock::note_poison();
                    p.into_inner()
                });
                c.drain_counter = c.drain_counter.saturating_add(1);
                c.fenced = true;
                c.drained_for = Some((c.observed_epoch, c.observed_generation.clone()));
            }
            self.inner.refresh_hot();
        })
    }

    /// Explicit confirmation after weights were loaded/reloaded: allow the
    /// switch to (epoch, generation) without waiting for another heartbeat.
    #[pyo3(signature = (epoch, generation=None))]
    fn fence_for_epoch(&self, epoch: u64, generation: Option<&str>) {
        self.guard("ffi", (), || {
            {
                let mut c = self.inner.control.lock().unwrap_or_else(|p| {
                    kvs3_sync::lock::note_poison();
                    p.into_inner()
                });
                c.drain_counter = c.drain_counter.saturating_add(1);
                c.fenced = true;
                let g = generation.unwrap_or("").to_string();
                if epoch >= c.observed_epoch {
                    c.observed_epoch = epoch;
                    if !g.is_empty() {
                        c.observed_generation = g.clone();
                    }
                }
                c.drained_for = Some((epoch, g));
            }
            self.inner.refresh_hot();
            self.inner.notify_dispatcher.notify_one();
        })
    }

    fn observed_epoch(&self) -> (u64, String) {
        self.guard("ffi", (0, String::new()), || {
            let c = self.inner.control.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            (c.observed_epoch, c.observed_generation.clone())
        })
    }

    fn stats(&self, py: Python<'_>) -> PyResult<PyObject> {
        self.guard("ffi", Ok(PyDict::new(py).into()), || {
            let dict = PyDict::new(py);
            for (k, v) in self.inner.stats_map() {
                dict.set_item(k, v)?;
            }
            Ok(dict.into())
        })
    }

    /// EN-14 frame: 8-byte little-endian generation + f64 values in
    /// `engine_metric_descs()` order.
    fn stats_frame<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyBytes>> {
        let bytes = self.guard("ffi", Vec::new(), || {
            let map = self.inner.stats_map();
            let generation = self.inner.frame_gen.fetch_add(1, Ordering::AcqRel) + 1;
            let mut out = Vec::with_capacity(8 + ENGINE_METRIC_DESCS.len() * 8);
            out.extend_from_slice(&generation.to_le_bytes());
            for (name, _kind, labels, _help) in ENGINE_METRIC_DESCS {
                let key = match labels.split_once('=') {
                    Some((_, value)) => format!("{name}:{value}"),
                    None => (*name).to_string(),
                };
                let v = map.get(&key).copied().unwrap_or(0.0);
                let v = if v.is_finite() { v } else { 0.0 };
                out.extend_from_slice(&v.to_le_bytes());
            }
            out
        });
        Ok(PyBytes::new(py, &bytes))
    }

    /// Drain EN-14 histogram samples as `(sample_id, f32 values)` (<=64 each).
    fn drain_samples(&self) -> Vec<(usize, Vec<f32>)> {
        self.guard("ffi", Vec::new(), || self.inner.sample_rings.drain())
    }

    fn current_ns_id(&self) -> String {
        self.guard("ffi", String::new(), || self.inner.current_ns_id())
    }

    fn close(&self, py: Python<'_>) {
        let inner = self.inner.clone();
        self.guard("ffi", (), || {
            py.allow_threads(|| {
                match self.lifecycle.enter_close() {
                    EnterClose::Done => return,
                    EnterClose::Run => {}
                }
                let _finish = CloseFinish {
                    life: &self.lifecycle,
                };
                if inner.closed.swap(true, Ordering::SeqCst) {
                    return;
                }
                inner.draining.store(true, Ordering::SeqCst);
                inner.exec.set_bit(read_exec::EXEC_CLOSED);
                inner.clear_prefetch_cache();
                fail_queued_reads(&inner, FAIL_LOCAL);
                fail_queued_puts(&inner, FAIL_SKIPPED);
                if inner.feat.read_v2 {
                    // Stop issuing new rows; let in-flight objects finish (AV-06).
                    inner.exec.end_all(&inner, read_exec::End::Closed, false);
                }
                let handle = inner
                    .rt_handle
                    .lock()
                    .unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    })
                    .clone();
                if let Some(handle) = handle {
                    handle.block_on(async {
                        loop {
                            let qa = inner
                                .queue
                                .lock()
                                .unwrap_or_else(|e| {
                                    kvs3_sync::lock::note_poison();
                                    e.into_inner()
                                })
                                .active_jobs;
                            let ea = inner.exec.active();
                            if qa == 0 && ea == 0 {
                                break;
                            }
                            let _ = tokio::time::timeout(
                                Duration::from_millis(20),
                                inner.notify_job_done.notified(),
                            )
                            .await;
                        }
                    });
                    // Loop flush until the queues are empty or 5 s elapse.
                    // Never wrap an in-flight publish/release RPC in an outer
                    // timeout: cancellation would drop the taken batch.
                    handle.block_on(flush_pending_until_empty_or(&inner, Duration::from_secs(5)));
                    let pending = {
                        let c = inner.control.lock().unwrap_or_else(|e| {
                            kvs3_sync::lock::note_poison();
                            e.into_inner()
                        });
                        (c.pending_publishes.len(), c.pending_releases.len())
                    };
                    if pending.0 > 0 || pending.1 > 0 {
                        crate::logging::log_raw(format!(
                            "kvs3-engine: close with {} pending publish(es), {} pending release(s)",
                            pending.0, pending.1
                        ));
                    }
                }
                let has_rdma_pending = !inner
                    .rdma_releases
                    .lock()
                    .unwrap_or_else(|p| {
                        kvs3_sync::lock::note_poison();
                        p.into_inner()
                    })
                    .is_empty();
                if has_rdma_pending {
                    // AV-06/ADR-16: wait for uncertain RDMA isolation before
                    // releasing the shared slot region.
                    inner.await_rdma_releases();
                }
                inner.loop_stop.store(true, Ordering::SeqCst);
                inner.prefault_stop.store(true, Ordering::SeqCst);
                if let Some(h) = inner
                    .prefault_handle
                    .lock()
                    .unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    })
                    .take()
                {
                    let _ = h.join();
                }
                inner.exec.endpoints().shutdown();
                inner.clear_rdma_transport();
                *inner.slot_region.write().unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                }) = None;
                *inner.rt_handle.lock().unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                }) = None;
                inner.ready.store(false, Ordering::Release);
                inner.refresh_hot();
                let rt = self
                    .runtime
                    .lock()
                    .unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    })
                    .take();
                if let Some(rt) = rt {
                    rt.shutdown_timeout(Duration::from_secs(2));
                }
            })
        });
    }
}

fn py_kv_pairs(kv: Option<&Bound<'_, PyAny>>) -> Vec<(String, String)> {
    let Some(obj) = kv else {
        return Vec::new();
    };
    let Ok(dict) = obj.downcast::<PyDict>() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(dict.len().min(12));
    for (k, v) in dict.iter() {
        if out.len() >= 12 {
            break;
        }
        let key = k
            .extract::<String>()
            .or_else(|_| k.str().map(|s| s.to_string()))
            .unwrap_or_default();
        let val = match v.extract::<String>() {
            Ok(s) => s,
            Err(_) => {
                if let Ok(b) = v.downcast::<PyBytes>() {
                    String::from_utf8_lossy(b.as_bytes()).into_owned()
                } else if let Ok(b) = v.extract::<bool>() {
                    b.to_string()
                } else if let Ok(i) = v.extract::<i64>() {
                    i.to_string()
                } else if let Ok(f) = v.extract::<f64>() {
                    f.to_string()
                } else {
                    v.str().map(|s| s.to_string()).unwrap_or_default()
                }
            }
        };
        out.push((key, val));
    }
    out
}

fn log_event_with_kv(
    event: &str,
    level: &str,
    msg: &str,
    req16: &str,
    kv: Option<&Bound<'_, PyAny>>,
) {
    let pairs = py_kv_pairs(kv);
    let refs: Vec<(&str, &str)> = pairs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let ctx = kvs3_common::obs::LogCtx {
        req16,
        ..Default::default()
    };
    kvs3_common::obs::log_event(event, level, &ctx, msg, &refs);
}

/// Module-level Python -> Rust structured log bridge (EN-22).
#[pyfunction]
#[pyo3(signature = (event, level = "info", msg = "", req16 = "", kv = None))]
fn log_event(event: &str, level: &str, msg: &str, req16: &str, kv: Option<&Bound<'_, PyAny>>) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        log_event_with_kv(event, level, msg, req16, kv);
    }));
}

impl Drop for Engine {
    fn drop(&mut self) {
        // AV-06: destructor must be bounded even when close() was skipped.
        // Stop/join the prefault thread, cancel live I/O, shut down endpoint
        // recovery, and bound runtime shutdown; never unmaps the vLLM slot
        // region or calls endpoint shutdown_background for live I/O.
        let _scope = enter_current_engine(Arc::as_ptr(&self.inner));
        let inner = self.inner.clone();
        inner.closed.store(true, Ordering::SeqCst);
        inner.draining.store(true, Ordering::SeqCst);
        inner.exec.set_bit(read_exec::EXEC_CLOSED);
        inner.loop_stop.store(true, Ordering::SeqCst);
        inner.prefault_stop.store(true, Ordering::SeqCst);
        if let Some(h) = inner
            .prefault_handle
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .take()
        {
            let _ = h.join();
        }
        inner.exec.end_all(&inner, read_exec::End::Closed, true);
        inner.exec.endpoints().shutdown();
        inner.clear_rdma_transport();
        *inner.slot_region.write().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        }) = None;
        *inner.rt_handle.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        }) = None;
        inner.ready.store(false, Ordering::Release);
        inner.refresh_hot();
        let rt = self
            .runtime
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .take();
        if let Some(rt) = rt {
            rt.shutdown_timeout(Duration::from_millis(300));
        }
    }
}

/// Validate an engine config JSON without starting an engine (§3.3).
#[pyfunction]
fn validate_config(json: &str) -> PyResult<()> {
    EngineConfig::parse(json, 0)
        .map(|_| ())
        .map_err(pyo3::exceptions::PyValueError::new_err)
}

pub(crate) const ENGINE_METRIC_DESCS: &[(&str, &str, &str, &str)] = &[
    ("absent_keys", "gauge", "", "Engine metric absent_keys"),
    ("block", "gauge", "", "Engine metric block"),
    ("breaker_state", "gauge", "", "Engine metric breaker_state"),
    (
        "breaker_write_state",
        "gauge",
        "",
        "Engine metric breaker_write_state",
    ),
    (
        "catalog_lag_seconds",
        "gauge",
        "",
        "Engine metric catalog_lag_seconds",
    ),
    (
        "catalog_timeline",
        "gauge",
        "",
        "Engine metric catalog_timeline",
    ),
    (
        "claim_retries",
        "counter",
        "",
        "Engine metric claim_retries",
    ),
    (
        "congested_total",
        "counter",
        "",
        "Engine metric congested_total",
    ),
    (
        "control_lock_hot",
        "counter",
        "",
        "Engine metric control_lock_hot",
    ),
    (
        "dropped_publishes",
        "gauge",
        "",
        "Engine metric dropped_publishes",
    ),
    (
        "dropped_publishes_queue_full",
        "gauge",
        "",
        "Engine metric dropped_publishes_queue_full",
    ),
    (
        "dropped_publishes_stale_ns",
        "gauge",
        "",
        "Engine metric dropped_publishes_stale_ns",
    ),
    ("fenced", "gauge", "", "Engine metric fenced"),
    ("filter_keys", "gauge", "", "Engine metric filter_keys"),
    (
        "frontier_counts_len",
        "gauge",
        "",
        "Engine metric frontier_counts_len",
    ),
    (
        "frontier_dropped",
        "gauge",
        "",
        "Engine metric frontier_dropped",
    ),
    ("frontier_len", "gauge", "", "Engine metric frontier_len"),
    (
        "frontier_rtt_ms",
        "gauge",
        "",
        "Engine metric frontier_rtt_ms",
    ),
    (
        "get_seg_chunks",
        "gauge",
        "",
        "Engine metric get_seg_chunks",
    ),
    (
        "get_seg_map_fail",
        "gauge",
        "",
        "Engine metric get_seg_map_fail",
    ),
    (
        "get_seg_range_ignored",
        "gauge",
        "",
        "Engine metric get_seg_range_ignored",
    ),
    (
        "get_seg_requests",
        "gauge",
        "",
        "Engine metric get_seg_requests",
    ),
    (
        "inflight_read_bytes",
        "gauge",
        "",
        "Engine metric inflight_read_bytes",
    ),
    ("key_cooldown", "gauge", "", "Engine metric key_cooldown"),
    (
        "log_dropped_total",
        "counter",
        "",
        "Engine metric log_dropped_total",
    ),
    ("mac_enabled", "gauge", "", "Engine metric mac_enabled"),
    ("miss_only", "gauge", "", "Engine metric miss_only"),
    (
        "none_hash_mismatch",
        "gauge",
        "",
        "Engine metric none_hash_mismatch",
    ),
    (
        "own_writes_keys",
        "gauge",
        "",
        "Engine metric own_writes_keys",
    ),
    ("panics_total", "counter", "", "Engine metric panics_total"),
    (
        "pending_publishes_len",
        "gauge",
        "",
        "Engine metric pending_publishes_len",
    ),
    (
        "pending_releases_len",
        "gauge",
        "",
        "Engine metric pending_releases_len",
    ),
    (
        "poisoned_total",
        "counter",
        "",
        "Engine metric poisoned_total",
    ),
    (
        "prefault_blocks",
        "gauge",
        "",
        "Engine metric prefault_blocks",
    ),
    (
        "prefault_blocks_done",
        "gauge",
        "",
        "Engine metric prefault_blocks_done",
    ),
    (
        "prefault_failed",
        "gauge",
        "",
        "Engine metric prefault_failed",
    ),
    (
        "prefault_forced",
        "gauge",
        "",
        "Engine metric prefault_forced",
    ),
    (
        "presence_adds_len",
        "gauge",
        "",
        "Engine metric presence_adds_len",
    ),
    (
        "presence_hold_us_max",
        "gauge",
        "",
        "Engine metric presence_hold_us_max",
    ),
    (
        "presence_removes_len",
        "gauge",
        "",
        "Engine metric presence_removes_len",
    ),
    (
        "presence_tentative_len",
        "gauge",
        "",
        "Engine metric presence_tentative_len",
    ),
    ("probe_total", "counter", "", "Engine metric probe_total"),
    (
        "publish_queue_len",
        "gauge",
        "",
        "Engine metric publish_queue_len",
    ),
    (
        "publish_replayed_total",
        "counter",
        "",
        "Engine metric publish_replayed_total",
    ),
    (
        "put_attempt_bytes",
        "gauge",
        "",
        "Engine metric put_attempt_bytes",
    ),
    ("put_attempts", "gauge", "", "Engine metric put_attempts"),
    (
        "put_durable_objects",
        "gauge",
        "",
        "Engine metric put_durable_objects",
    ),
    (
        "put_orphan_bytes",
        "gauge",
        "",
        "Engine metric put_orphan_bytes",
    ),
    (
        "put_physical_wa",
        "gauge",
        "",
        "Engine metric put_physical_wa",
    ),
    (
        "put_rate_bytes_per_s",
        "gauge",
        "",
        "Engine metric put_rate_bytes_per_s",
    ),
    (
        "put_seg_chunks",
        "gauge",
        "",
        "Engine metric put_seg_chunks",
    ),
    (
        "put_seg_fallbacks",
        "gauge",
        "",
        "Engine metric put_seg_fallbacks",
    ),
    (
        "put_seg_objects",
        "gauge",
        "",
        "Engine metric put_seg_objects",
    ),
    (
        "put_temp_objects",
        "gauge",
        "",
        "Engine metric put_temp_objects",
    ),
    (
        "queued_read_bytes",
        "gauge",
        "",
        "Engine metric queued_read_bytes",
    ),
    ("rdma_declines", "gauge", "", "Engine metric rdma_declines"),
    ("rdma_degraded", "gauge", "", "Engine metric rdma_degraded"),
    ("rdma_enabled", "gauge", "", "Engine metric rdma_enabled"),
    (
        "rdma_fallbacks",
        "gauge",
        "",
        "Engine metric rdma_fallbacks",
    ),
    (
        "rdma_get_bytes",
        "gauge",
        "",
        "Engine metric rdma_get_bytes",
    ),
    (
        "rdma_get_objects",
        "gauge",
        "",
        "Engine metric rdma_get_objects",
    ),
    ("rdma_mode", "gauge", "", "Engine metric rdma_mode"),
    (
        "rdma_pending_releases",
        "gauge",
        "",
        "Engine metric rdma_pending_releases",
    ),
    (
        "rdma_put_bytes",
        "gauge",
        "",
        "Engine metric rdma_put_bytes",
    ),
    (
        "rdma_put_declines",
        "gauge",
        "",
        "Engine metric rdma_put_declines",
    ),
    (
        "rdma_put_fallbacks",
        "gauge",
        "",
        "Engine metric rdma_put_fallbacks",
    ),
    (
        "rdma_put_objects",
        "gauge",
        "",
        "Engine metric rdma_put_objects",
    ),
    (
        "rdma_put_uncertain",
        "gauge",
        "",
        "Engine metric rdma_put_uncertain",
    ),
    (
        "rdma_uncertain",
        "gauge",
        "",
        "Engine metric rdma_uncertain",
    ),
    (
        "read_demand_bytes_per_s",
        "gauge",
        "",
        "Engine metric read_demand_bytes_per_s",
    ),
    ("read_enabled", "gauge", "", "Engine metric read_enabled"),
    (
        "read_permits_cwnd",
        "gauge",
        "",
        "Engine metric read_permits_cwnd",
    ),
    (
        "read_permits_in_use",
        "gauge",
        "",
        "Engine metric read_permits_in_use",
    ),
    (
        "read_share_bytes_per_s",
        "gauge",
        "",
        "Engine metric read_share_bytes_per_s",
    ),
    ("ready", "gauge", "", "Engine metric ready"),
    (
        "report_access_dropped",
        "gauge",
        "",
        "Engine metric report_access_dropped",
    ),
    (
        "report_buf_absent_len",
        "gauge",
        "",
        "Engine metric report_buf_absent_len",
    ),
    (
        "report_buf_access_len",
        "gauge",
        "",
        "Engine metric report_buf_access_len",
    ),
    (
        "report_buf_corrupt_len",
        "gauge",
        "",
        "Engine metric report_buf_corrupt_len",
    ),
    (
        "report_buf_frontier_len",
        "gauge",
        "",
        "Engine metric report_buf_frontier_len",
    ),
    ("retry_denied", "counter", "", "Engine metric retry_denied"),
    (
        "slot_conflict",
        "counter",
        "",
        "Engine metric slot_conflict",
    ),
    (
        "switch_attempts",
        "gauge",
        "",
        "Engine metric switch_attempts",
    ),
    (
        "switch_pending",
        "gauge",
        "",
        "Engine metric switch_pending",
    ),
    ("would_eject", "gauge", "", "Engine metric would_eject"),
    ("write_block", "gauge", "", "Engine metric write_block"),
    (
        "write_budget_denied",
        "gauge",
        "",
        "Engine metric write_budget_denied",
    ),
    (
        "write_budget_enforced",
        "gauge",
        "",
        "Engine metric write_budget_enforced",
    ),
    (
        "write_budget_refunded_bytes",
        "gauge",
        "",
        "Engine metric write_budget_refunded_bytes",
    ),
    (
        "write_durability_temp",
        "gauge",
        "",
        "Engine metric write_durability_temp",
    ),
    ("write_enabled", "gauge", "", "Engine metric write_enabled"),
    (
        "write_share_bytes_per_s",
        "gauge",
        "",
        "Engine metric write_share_bytes_per_s",
    ),
    ("write_tokens", "gauge", "", "Engine metric write_tokens"),
    (
        "zero_copy_bytes",
        "gauge",
        "",
        "Engine metric zero_copy_bytes",
    ),
    (
        "zero_copy_objects",
        "gauge",
        "",
        "Engine metric zero_copy_objects",
    ),
    (
        "admit_bandwidth_bytes_per_s",
        "gauge",
        "kind=cap",
        "Admission bandwidth cap",
    ),
    (
        "admit_bandwidth_bytes_per_s",
        "gauge",
        "kind=grant",
        "Admission bandwidth grant",
    ),
    (
        "admit_bandwidth_bytes_per_s",
        "gauge",
        "kind=offer",
        "Admission bandwidth offer",
    ),
    (
        "admit_bandwidth_bytes_per_s",
        "gauge",
        "kind=admit",
        "Admission bandwidth admit",
    ),
    (
        "read_permits",
        "gauge",
        "kind=granted",
        "Fleet GET permits granted",
    ),
    (
        "read_permits",
        "gauge",
        "kind=in_use",
        "Fleet GET permits in use",
    ),
    (
        "read_permits",
        "gauge",
        "kind=cwnd",
        "Fleet GET permit congestion window",
    ),
];

/// Metric description table for EN-14: (name, kind, labels, help) 4-tuples.
/// This is the single descriptor source used by Python `Emitter`/
/// `_engine_metric_defs` and matches `stats_frame()` index order.
#[pyfunction]
fn engine_metric_descs() -> Vec<(String, String, String, String)> {
    ENGINE_METRIC_DESCS
        .iter()
        .map(|(n, k, l, h)| (n.to_string(), k.to_string(), l.to_string(), h.to_string()))
        .collect()
}

#[pyfunction]
fn __build_id__() -> &'static str {
    env!("KVS3_BUILD_ID")
}

#[pyfunction]
fn __version__() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Engine>()?;
    m.add_class::<Completion>()?;
    m.add_function(wrap_pyfunction!(__build_id__, m)?)?;
    m.add_function(wrap_pyfunction!(__version__, m)?)?;
    m.add_function(wrap_pyfunction!(validate_config, m)?)?;
    m.add_function(wrap_pyfunction!(engine_metric_descs, m)?)?;
    m.add_function(wrap_pyfunction!(log_event, m)?)?;
    Ok(())
}

#[cfg(test)]
mod tests;
