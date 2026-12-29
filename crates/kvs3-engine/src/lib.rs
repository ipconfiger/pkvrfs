#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime};

use kvs3_common::fuse16::Fuse16;
use kvs3_common::key::{inst16, key_id_from_offload_into};
use kvs3_common::ns::{sha256_hex, Descriptor};
use kvs3_common::proto::*;
use kvs3_common::s3::http1::{HttpConfig, S3Store};
use kvs3_common::s3::sigv4::{amz_date_from_epoch, epoch_now, Credentials};
use kvs3_common::s3::ObjectStore;
use kvs3_common::snapfmt::DecodedSnapshot;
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
mod flags;
mod frontier;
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
use frontier::FrontierState;
use kvcat_client::{DeltaResult, KvcatClient};
use metrics::EngineMetrics;
use presence::{PresKey, Presence};
use slots::SlotRegion;

pub(crate) fn mono_now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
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
pub(crate) fn select_publish_batch_with_drops(
    orig: Vec<(String, ObjMeta)>,
    ns_id: &str,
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
                || (matched.len() < PUBLISH_BATCH_MAX_OBJS
                    && matched_bytes.saturating_add(est) <= PUBLISH_BATCH_MAX_BYTES));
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
            .unwrap()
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

pub(crate) struct ControlState {
    pub seq: u64,
    pub report_buf: ReportBuffer,
    pub pending_publishes: Vec<(String, ObjMeta)>,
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
    pub switch_pending: bool,
    pub switch_in_flight: bool,
    pub switch_attempts: u32,
    pub switch_last_error: String,
    pub switch_retry_at: Option<Instant>,
    pub none_hash_mismatch: bool,
    pub last_weights_version: Option<String>,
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
}

impl Default for ControlState {
    fn default() -> Self {
        Self {
            seq: 0,
            report_buf: ReportBuffer::default(),
            pending_publishes: Vec::new(),
            pending_releases: Vec::new(),
            local_epoch: 0,
            local_generation: String::new(),
            observed_epoch: 0,
            observed_generation: String::new(),
            drain_counter: 0,
            drained_for: None,
            switch_target: None,
            switch_pending: false,
            switch_in_flight: false,
            switch_attempts: 0,
            switch_last_error: String::new(),
            switch_retry_at: None,
            none_hash_mismatch: false,
            last_weights_version: None,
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
pub(crate) struct RdmaDegradeState {
    consecutive_failures: u32,
    degraded: bool,
    degraded_until_ms: u64,
}

pub(crate) struct EngineInner {
    pub cfg: EngineConfig,
    pub ns: RwLock<NsInfo>,
    pub row_bytes: usize,
    pub presence: RwLock<Presence>,
    pub breaker: Mutex<Breaker>,
    pub write_breaker: Mutex<Breaker>,
    pub ready: AtomicBool,
    /// AV-01/CS-01 read/write block reason bitmap; non-zero => MISS-only.
    pub block: AtomicU32,
    /// Write-only block bitmap (AV-01 TEMP_BUCKET).
    pub write_block: AtomicU32,
    pub frontier: FrontierState,
    pub boot_id: String,
    pub draining: AtomicBool,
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
    pub publish_mu: tokio::sync::Mutex<()>,
    pub get_sem: tokio::sync::Semaphore,
    pub put_sem: tokio::sync::Semaphore,
}

impl EngineInner {
    pub(crate) fn now_ms(&self) -> u64 {
        mono_now_ms()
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

    pub(crate) fn current_ns_id(&self) -> String {
        // Always the namespace actually in use (also while fenced: the last
        // committed ns, never a placeholder) — R2-17.
        self.ns.read().unwrap().ns_id.clone()
    }

    /// One control-lock acquisition for the GET hot path: return the live S3
    /// store and the pre-derived MAC key together instead of locking twice.
    pub(crate) fn get_s3_and_mac_key(&self) -> Result<(Arc<S3Store>, Option<[u8; 32]>), String> {
        let ctrl = self.control.lock().unwrap();
        match ctrl.s3.clone() {
            Some(s3) => Ok((s3, ctrl.mac_key_derived)),
            None => Err("s3 not initialized".into()),
        }
    }

    pub(crate) fn current_generation(&self) -> String {
        self.control.lock().unwrap().local_generation.clone()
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

    pub(crate) fn apply_decoded_snapshot(&self, snap: DecodedSnapshot) -> Result<(), String> {
        let seq = snap.seq;
        let keys = snap.keys;
        // Consume the decoded snapshot and move the fingerprint buffer into
        // the Fuse16 filter instead of cloning a multi-MB buffer.
        let filter = snap.into_filter()?;
        self.presence
            .write()
            .unwrap()
            .apply_snapshot(seq, filter, keys);
        self.control.lock().unwrap().seq = seq;
        Ok(())
    }

    pub(crate) fn push_completion(&self, c: CompletionData) {
        if c.kind == JobKind::Load {
            self.metrics.note_load_outcome(c.outcome.as_str());
        }
        self.completions.lock().unwrap().push_back(c);
        self.notify_dispatcher.notify_one();
    }

    /// Set or clear one reason bit; returns true iff availability changed
    /// (old == 0) != (new == 0) for a single log at the caller (CS-01).
    pub(crate) fn set_block_bit(&self, bit: u32, on: bool) -> bool {
        let old = if on {
            self.block.fetch_or(bit, Ordering::AcqRel)
        } else {
            self.block.fetch_and(!bit, Ordering::AcqRel)
        };
        let new = if on { old | bit } else { old & !bit };
        (old == 0) != (new == 0)
    }

    pub(crate) fn note_frontier_raw(&self, key: &[u8], req_tag: &str) -> u32 {
        let Some(raw) = frontier::raw36(key) else {
            return 0;
        };
        self.frontier.note(&raw, req_tag, &self.metrics) as u32
    }

    pub(crate) fn set_rdma_transport(&self, t: Arc<dyn rdma::RdmaTransport>) {
        *self.rdma.write().unwrap() = Some(t);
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
        let st = self.rdma_degrade.lock().unwrap();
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
        let mut st = self.rdma_degrade.lock().unwrap();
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
            eprintln!(
                "kvs3-engine: RDMA adaptive fallback degraded after {threshold} consecutive failures for {cooldown_ms}ms; using HTTP"
            );
        }
    }

    /// Record one successful actual RDMA attempt (native GET transfer or
    /// multipart RDMA PUT success). Clears degradation and resets the
    /// consecutive failure counter.
    pub(crate) fn note_rdma_success(&self) {
        let mut st = self.rdma_degrade.lock().unwrap();
        st.consecutive_failures = 0;
        if st.degraded {
            st.degraded = false;
            st.degraded_until_ms = 0;
            self.metrics.set_rdma_degraded(false);
            eprintln!("kvs3-engine: RDMA adaptive fallback recovered; RDMA re-enabled");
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
            self.rdma.read().unwrap().clone()
        } else {
            None
        }
    }

    pub(crate) fn clear_rdma_transport(&self) {
        *self.rdma.write().unwrap() = None;
        self.metrics.set_rdma_enabled(false);
    }

    /// Clear all prefetch entries and bump the cache epoch so in-flight tasks
    /// discard their results. Called on ns switch, drain and close.
    pub(crate) fn clear_prefetch_cache(&self) {
        self.prefetch.lock().unwrap().clear();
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
        let mut c = self.prefetch.lock().unwrap();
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
        let mut c = self.prefetch.lock().unwrap();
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
        let mut q = self.rdma_releases.lock().unwrap();
        q.push_back(rdma::RdmaRelease { token, ready_at_ms });
        self.metrics.set_rdma_pending_releases(q.len());
        token
    }

    pub(crate) fn take_ready_rdma_releases(&self) -> Vec<u64> {
        let now = mono_now_ms();
        let mut q = self.rdma_releases.lock().unwrap();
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
                let q = self.rdma_releases.lock().unwrap();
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
        eprintln!("kvs3-engine: FAIL_CONFIG: {context}");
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
            let mut ctrl = self.control.lock().unwrap();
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
        let mut ctrl = self.control.lock().unwrap();
        if ctrl.report_buf.absent.len() < REPORT_BUF_CAP {
            ctrl.report_buf.absent.push(AbsentReport {
                key: key.to_string(),
                reason: reason.to_string(),
            });
        }
    }

    pub(crate) fn queue_corrupt(&self, key: &str, reason: &str) {
        let mut ctrl = self.control.lock().unwrap();
        if ctrl.report_buf.corrupt.len() < REPORT_BUF_CAP {
            ctrl.report_buf.corrupt.push(AbsentReport {
                key: key.to_string(),
                reason: reason.to_string(),
            });
        }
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

    /// Raw offload-key variant of mark_absent: marks the compact presence key
    /// directly and only formats the kid string for the report buffer.
    pub(crate) fn mark_absent_raw_key(&self, key: &[u8], reason: &str, corrupt: bool) {
        let seq = self.control.lock().unwrap().seq;
        self.presence
            .write()
            .unwrap()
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

    pub(crate) fn enqueue_publishes(&self, ns_id: &str, objs: Vec<ObjMeta>) {
        let incoming: Vec<(String, ObjMeta)> =
            objs.into_iter().map(|o| (ns_id.to_string(), o)).collect();
        let drops = {
            let mut ctrl = self.control.lock().unwrap();
            merge_publish_into_with_drops(&mut ctrl.pending_publishes, incoming, true)
        };
        if drops.count > 0 {
            self.metrics.dropped_publish_queue_full(drops.count);
            eprintln!(
                "kvs3-engine: pending_publishes full, dropped {} publish(es)",
                drops.count
            );
        }
        if drops.bytes > 0 {
            self.metrics.add_put_orphan_bytes(drops.bytes);
        }
        self.notify_publish.notify_one();
    }

    pub(crate) fn enqueue_releases(&self, ns_id: &str, keys: Vec<String>) {
        let mut ctrl = self.control.lock().unwrap();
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
        self.breaker.lock().unwrap().is_closed(now_s)
    }

    pub(crate) fn write_breaker_closed(&self) -> bool {
        let now_s = mono_now_ms() as f64 / 1000.0;
        self.write_breaker.lock().unwrap().is_closed(now_s)
    }

    pub(crate) fn is_read_ready(&self) -> bool {
        if self.closed.load(Ordering::Relaxed)
            || !self.ready.load(Ordering::Relaxed)
            || self.block.load(Ordering::Relaxed) != 0
        {
            return false;
        }
        let ctrl = self.control.lock().unwrap();
        if ctrl.fenced || !ctrl.switch_read_ok || !ctrl.read_enabled {
            return false;
        }
        drop(ctrl);
        self.read_breaker_closed()
    }

    /// Write readiness excluding token-bucket pacing (fenced, flags, closed,
    /// breaker). Used to fast-fail queued PUTs (R2-37).
    pub(crate) fn write_gate_ready(&self) -> bool {
        if self.closed.load(Ordering::Relaxed)
            || !self.ready.load(Ordering::Relaxed)
            || self.block.load(Ordering::Relaxed) != 0
            || self.write_block.load(Ordering::Relaxed) != 0
        {
            return false;
        }
        let ctrl = self.control.lock().unwrap();
        if ctrl.fenced
            || !ctrl.switch_read_ok
            || !ctrl.read_enabled
            || !ctrl.switch_write_ok
            || !ctrl.write_enabled
        {
            return false;
        }
        drop(ctrl);
        self.read_breaker_closed() && self.write_breaker_closed()
    }

    pub(crate) fn is_write_ready(&self) -> bool {
        if !self.write_gate_ready() {
            return false;
        }
        let now_ms = mono_now_ms();
        let mut b = self.budget.lock().unwrap();
        b.write_ready(now_ms)
    }

    pub(crate) fn try_take_write_bytes(&self, bytes: u64) -> bool {
        self.budget
            .lock()
            .unwrap()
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
            let ctrl = self.control.lock().unwrap();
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
            let p = self.presence.read().unwrap();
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
            let mut br = self.breaker.lock().unwrap();
            br.state(now_s);
            br.state_code() as f64
        };
        let breaker_write_state = {
            let mut bw = self.write_breaker.lock().unwrap();
            bw.state(now_s);
            bw.state_code() as f64
        };
        let b = self.budget.lock().unwrap();
        map.insert("filter_keys".into(), filter_keys);
        map.insert("catalog_lag_seconds".into(), lag);
        map.insert("breaker_state".into(), breaker_state);
        map.insert("breaker_write_state".into(), breaker_write_state);
        map.insert("read_share_bytes_per_s".into(), b.b_share());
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
        for (outcome, count) in self.metrics.load_outcome_snapshot() {
            map.insert(format!("load_outcome_total:{outcome}"), count as f64);
        }
        for (result, count) in self.metrics.write_rows_snapshot() {
            map.insert(format!("write_rows_total:{result}"), count as f64);
        }
        for (reason, count) in self.metrics.register_rejected_snapshot() {
            map.insert(format!("register_rejected_total:{reason}"), count as f64);
            map.insert(format!("register_rejected:{reason}"), count as f64);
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
    HttpConfig {
        connect_timeout: Duration::from_millis(get_ms.min(3000)),
        read_timeout: Duration::from_millis(get_ms),
        write_timeout: Duration::from_millis(put_ms),
        total_timeout: None,
        max_idle_per_host: pool,
        max_hosts: pool,
        keepalive: true,
        ..Default::default()
    }
}

fn build_s3(cfg: &EngineConfig) -> Result<Arc<S3Store>, String> {
    let creds = load_credentials(cfg)?;
    let hc = s3_http_config(cfg);
    Ok(Arc::new(S3Store::with_http_config(
        cfg.endpoints.clone(),
        &cfg.bucket,
        &cfg.region,
        creds,
        hc,
    )))
}

/// Reload credentials from credentials_file/env and replace the live S3Store.
/// Called when the credentials file changes or a 401/403 signature error is
/// observed (C-2 residual).
pub(crate) fn refresh_s3_credentials(inner: &Arc<EngineInner>) -> Result<Arc<S3Store>, String> {
    let fresh = build_s3(&inner.cfg)?;
    let stamp = credentials_file_mtime(&inner.cfg);
    let mut ctrl = inner.control.lock().unwrap();
    ctrl.s3 = Some(fresh.clone());
    ctrl.creds_mtime = stamp;
    ctrl.creds_mtime_set = true;
    Ok(fresh)
}

async fn fetch_snapshot(
    inner: &Arc<EngineInner>,
    kvcat: &Arc<KvcatClient>,
    s3: &Arc<S3Store>,
    ns_id: &str,
    allow_s3_fallback: bool,
) -> Result<DecodedSnapshot, String> {
    match kvcat.snapshot(ns_id).await {
        Ok(s) => {
            if s.ns != ns_id {
                eprintln!(
                    "kvs3-engine: kvcat snapshot ns mismatch: want {ns_id}, got {}",
                    s.ns
                );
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
    let tok = text.trim().to_string();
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

fn weights_version_path(inner: &Arc<EngineInner>) -> Option<String> {
    inner
        .cfg
        .namespace
        .weights_version_file
        .clone()
        .or_else(|| {
            inner
                .ns
                .read()
                .unwrap()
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
    inner.block.fetch_and(
        !(BLOCK_DESCRIPTOR | BLOCK_BUCKET | BLOCK_DUPLICATE),
        Ordering::AcqRel,
    );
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
            let old = inner
                .write_block
                .fetch_or(WRITE_BLOCK_TEMP_BUCKET, Ordering::AcqRel);
            if old & WRITE_BLOCK_TEMP_BUCKET == 0 {
                inner.record_config_error(&format!(
                    "authority temp_bucket mismatch: local '{}' authority '{}'",
                    lt, rt
                ));
            }
        } else {
            inner
                .write_block
                .fetch_and(!WRITE_BLOCK_TEMP_BUCKET, Ordering::AcqRel);
        }
        if !auth.meta_bucket.is_empty() && auth.meta_bucket != inner.cfg.catalog_meta_bucket {
            eprintln!(
                "kvs3-engine: WARNING authority meta_bucket '{}' differs from local '{}'",
                auth.meta_bucket, inner.cfg.catalog_meta_bucket
            );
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
        inner.block.fetch_or(bit, Ordering::AcqRel);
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
    eprintln!(
        "kvs3-engine: register_rejected ns={} fields={:?} want_bucket={} got_bucket={}",
        ns.ns_id, fields, inner.cfg.bucket, got_bucket
    );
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
        row_bytes: inner.row_bytes as u64,
        ..Default::default()
    };
    match kvcat.register_req(&ns.ns_id, &reg_req).await {
        Ok((200, resp)) => {
            handle_register_ok(inner, &resp);
            return Ok(());
        }
        Ok((409, resp)) => {
            handle_register_409(inner, ns, &resp);
            if strict_mismatch {
                return Err(format!("descriptor mismatch fields {:?}", resp.fields));
            }
            return Ok(());
        }
        Ok((status, _)) => return Err(format!("register status {status}")),
        Err(e) => {
            if !allow_s3_fallback {
                return Err(format!("kvcat register unavailable: {e}"));
            }
        }
    }
    // S3 fallback: _ns/<ns_id>.json in the model bucket (static mode only).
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
        inner
            .block
            .fetch_and(!(BLOCK_DESCRIPTOR | BLOCK_BUCKET), Ordering::AcqRel);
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
            inner
                .block
                .fetch_and(!(BLOCK_DESCRIPTOR | BLOCK_BUCKET), Ordering::AcqRel);
            Ok(())
        } else {
            inner.block.fetch_or(BLOCK_DESCRIPTOR, Ordering::AcqRel);
            inner.metrics.inc_register_rejected("descriptor");
            eprintln!("kvs3-engine: descriptor mismatch fields {:?}", diff);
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
    eprintln!("kvs3-engine: WARNING {msg}");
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
        let existing = inner.control.lock().unwrap().s3.clone();
        if let Some(s) = existing {
            s
        } else {
            let s = build_s3(&inner.cfg)?;
            let stamp = credentials_file_mtime(&inner.cfg);
            let mut ctrl = inner.control.lock().unwrap();
            ctrl.s3 = Some(s.clone());
            ctrl.creds_mtime = stamp;
            ctrl.creds_mtime_set = true;
            s
        }
    };
    let kvcat = {
        let existing = inner.control.lock().unwrap().kvcat.clone();
        if let Some(k) = existing {
            k
        } else {
            let token = load_catalog_token(&inner.cfg)?;
            let k = Arc::new(KvcatClient::new(&inner.cfg.catalog_url, token));
            inner.control.lock().unwrap().kvcat = Some(k.clone());
            k
        }
    };
    run_startup_probe(inner, &s3).await?;
    let fenced_cfg = inner.cfg.namespace.weights_epoch.starts_with("fenced");
    let start_drain = inner.control.lock().unwrap().drain_counter;
    let mut new_ns = inner.ns.read().unwrap().clone();
    let mut epoch = 0u64;
    let mut generation = String::new();
    if fenced_cfg {
        let (e, g) = kvcat
            .epoch_info()
            .await
            .map_err(|e| format!("kvcat epoch unavailable: {e}"))?;
        epoch = e;
        generation = g;
        let new_id = new_ns.recompute_for_epoch_gen(epoch, &generation);
        eprintln!("kvs3-engine: fenced init epoch {epoch} generation {generation} ns {new_id}");
    }
    // Snapshot is fetched before committing the namespace; fenced mode is
    // allowed to fall back to the same namespace's S3 snapshot (R2-03).
    let snap = fetch_snapshot(inner, &kvcat, &s3, &new_ns.ns_id, true).await?;
    register_descriptor_for(inner, &kvcat, &s3, &new_ns, !fenced_cfg, false).await?;
    *inner.ns.write().unwrap() = new_ns;
    // W8: a namespace change invalidates all scratch prefetch entries.
    inner.clear_prefetch_cache();
    inner.apply_decoded_snapshot(snap)?;
    {
        let mut ctrl = inner.control.lock().unwrap();
        if fenced_cfg {
            ctrl.local_epoch = epoch;
            ctrl.local_generation = generation.clone();
            ctrl.observed_epoch = epoch;
            ctrl.observed_generation = generation;
        }
        if ctrl.none_hash_mismatch {
            ctrl.none_hash_mismatch = false;
            inner.set_block_bit(BLOCK_NONE_HASH, false);
        }
        // Preserve any drain fence raised during init (R2-05).
        let keep_fence = ctrl.drain_counter != start_drain || ctrl.drained_for.is_some();
        ctrl.fenced = keep_fence;
        if !keep_fence {
            ctrl.drained_for = None;
        }
    }
    inner.ready.store(true, Ordering::Relaxed);
    Ok(())
}

async fn attempt_switch(
    inner: &Arc<EngineInner>,
    target_epoch: u64,
    target_gen: &str,
) -> Result<bool, String> {
    let start_drain = inner.control.lock().unwrap().drain_counter;
    {
        let c = inner.control.lock().unwrap();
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
            return Ok(false);
        }
    }
    let kvcat = get_kvcat(inner)?;
    let s3 = get_s3(inner)?;
    let mut new_ns = inner.ns.read().unwrap().clone();
    let old_ns = new_ns.ns_id.clone();
    let new_id = new_ns.recompute_for_epoch_gen(target_epoch, target_gen);
    eprintln!(
        "kvs3-engine: epoch switch phase 1 epoch {target_epoch} generation {target_gen} ns {old_ns} -> {new_id}"
    );
    register_descriptor_for(inner, &kvcat, &s3, &new_ns, false, true).await?;
    let snap = fetch_snapshot(inner, &kvcat, &s3, &new_id, true).await?;
    let snap_seq = snap.seq;
    let snap_keys = snap.keys;
    let filter = snap.into_filter()?;
    // All remote steps succeeded. Mark fenced during the commit window so
    // readers never observe a half-switched namespace.
    let keep_fenced = {
        let mut ctrl = inner.control.lock().unwrap();
        ctrl.fenced = true;
        ctrl.drain_counter != start_drain
    };
    *inner.ns.write().unwrap() = new_ns;
    // W8: namespace switch invalidates prefetch entries whose ns_id is stale.
    inner.clear_prefetch_cache();
    {
        let mut p = inner.presence.write().unwrap();
        p.reset();
        p.apply_snapshot(snap_seq, filter, snap_keys);
    }
    {
        let mut ctrl = inner.control.lock().unwrap();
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
    }
    Ok(keep_fenced)
}

fn spawn_switch_task(inner: Arc<EngineInner>) {
    let handle = inner.rt_handle.lock().unwrap().clone();
    let Some(handle) = handle else {
        return;
    };
    {
        let mut ctrl = inner.control.lock().unwrap();
        if ctrl.switch_in_flight {
            return;
        }
        ctrl.switch_in_flight = true;
        ctrl.switch_pending = true;
    }
    handle.spawn(async move {
        let mut backoff_ms = 200u64;
        loop {
            if inner.closed.load(Ordering::Relaxed) {
                break;
            }
            let target = { inner.control.lock().unwrap().switch_target.clone() };
            let Some((te, tg)) = target else {
                break;
            };
            match attempt_switch(&inner, te, &tg).await {
                Ok(keep_fenced) => {
                    {
                        let mut ctrl = inner.control.lock().unwrap();
                        ctrl.switch_target = None;
                        ctrl.switch_pending = false;
                        ctrl.switch_in_flight = false;
                        ctrl.switch_attempts = 0;
                        ctrl.switch_last_error.clear();
                        ctrl.switch_retry_at = None;
                    }
                    eprintln!(
                        "kvs3-engine: epoch switch committed epoch={te} generation={tg} keep_fenced={keep_fenced}"
                    );
                    inner.notify_dispatcher.notify_one();
                    inner.notify_publish.notify_one();
                    inner.notify_job_done.notify_waiters();
                    return;
                }
                Err(e) => {
                    let attempts;
                    let still = {
                        let mut ctrl = inner.control.lock().unwrap();
                        ctrl.switch_last_error = e.clone();
                        ctrl.switch_attempts = ctrl.switch_attempts.saturating_add(1);
                        attempts = ctrl.switch_attempts;
                        ctrl.fenced = true;
                        ctrl.switch_retry_at =
                            Some(Instant::now() + Duration::from_millis(backoff_ms));
                        ctrl.switch_target.is_some()
                    };
                    eprintln!(
                        "kvs3-engine: switch attempt {attempts} failed: {e}; retrying in {backoff_ms}ms"
                    );
                    if !still {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                    backoff_ms = (backoff_ms * 2).min(5000);
                }
            }
        }
        let mut ctrl = inner.control.lock().unwrap();
        ctrl.switch_in_flight = false;
    });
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
    let i6 = inner.clone();
    handle.spawn(async move {
        publish_loop(i6).await;
    });
    let i7 = inner.clone();
    handle.spawn(async move {
        frontier::frontier_loop(i7).await;
    });
    let i8 = inner.clone();
    handle.spawn(async move {
        background_probe_put(i8).await;
    });
}

fn probe_key(inner: &EngineInner) -> String {
    format!("kv/_kvs3_probe/{}", inst16(&inner.cfg.instance_id))
}

fn log_probe_failed(op: &str, status: impl std::fmt::Display) {
    eprintln!("kvs3-engine: probe_failed op={op} status={status}");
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
                eprintln!("kvs3-engine: background init failed: {e}");
                tokio::time::sleep(Duration::from_secs(backoff)).await;
                backoff = (backoff * 2).min(30);
            }
        }
    }
}

pub(crate) fn release_put_accounting(inner: &Arc<EngineInner>, job: &PutJob) {
    let bytes = (job.keys.len() as u64).saturating_mul(inner.row_bytes as u64);
    {
        let mut p = inner.presence.write().unwrap();
        for key in &job.keys {
            p.remove_pending_write_raw(key);
        }
    }
    let mut b = inner.budget.lock().unwrap();
    b.inflight_write_bytes = b.inflight_write_bytes.saturating_sub(bytes);
}

/// Complete queued jobs whose deadline already passed with FAIL_CANCELLED.
pub(crate) fn expire_queued(inner: &Arc<EngineInner>, now: Instant) -> usize {
    let (exp_reads, exp_puts) = {
        let mut q = inner.queue.lock().unwrap();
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
        let mut q = inner.queue.lock().unwrap();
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
        let mut q = inner.queue.lock().unwrap();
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
        let p = inner.presence.read().unwrap();
        (p.add_count() + p.remove_count(), p.filter_keys())
    };
    if !should_compact_presence(delta_len, filter_keys, last_compact.elapsed()) {
        return false;
    }
    match fetch_snapshot(inner, kvcat, s3, ns_id, true).await {
        Ok(snap) => {
            if inner.current_ns_id() != ns_id || inner.current_generation() != generation {
                eprintln!(
                    "kvs3-engine: discarding stale presence-compaction snapshot for old ns {ns_id}"
                );
                return false;
            }
            let old_seq = inner.control.lock().unwrap().seq;
            if snap.seq < old_seq {
                eprintln!(
                    "kvs3-engine: presence-compaction snapshot seq {} behind control seq {}; keeping current state",
                    snap.seq, old_seq
                );
                return false;
            }
            match inner.apply_decoded_snapshot(snap) {
                Ok(()) => {
                    inner.control.lock().unwrap().catalog_down_start = None;
                    *last_compact = Instant::now();
                    true
                }
                Err(e) => {
                    eprintln!("kvs3-engine: presence-compaction snapshot apply failed: {e}");
                    false
                }
            }
        }
        Err(e) => {
            eprintln!("kvs3-engine: presence-compaction snapshot fetch failed: {e}");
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
    p.set_tentative_kids(
        d.tentative.iter().map(|t| (t.key.as_str(), t.ttl_ms)),
        now_ms,
    );
}

async fn delta_loop(inner: Arc<EngineInner>) {
    let mut interval = tokio::time::interval(Duration::from_millis(DELTA_POLL_MS));
    interval.tick().await;
    let mut last_presence_compact = Instant::now();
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
        let seq = inner.control.lock().unwrap().seq;
        match kvcat.delta(&ns_id, seq).await {
            Ok(DeltaResult::Delta(d)) => {
                if inner.current_ns_id() != ns_id || inner.current_generation() != generation {
                    eprintln!("kvs3-engine: discarding stale delta response for old ns {ns_id}");
                    continue;
                }
                {
                    let now_ms = mono_now_ms();
                    let mut p = inner.presence.write().unwrap();
                    apply_delta_to_presence(&mut p, &d, now_ms);
                }
                let mut ctrl = inner.control.lock().unwrap();
                ctrl.seq = d.seq;
                ctrl.catalog_down_start = None;
            }
            Ok(DeltaResult::TooFarBehind(_)) => {
                // 410: reload snapshot atomically; read_ready stays true during reload.
                match fetch_snapshot(&inner, &kvcat, &s3, &ns_id, true).await {
                    Ok(snap) => {
                        if inner.current_ns_id() != ns_id
                            || inner.current_generation() != generation
                        {
                            eprintln!(
                                "kvs3-engine: discarding stale snapshot reload for old ns {ns_id}"
                            );
                            continue;
                        }
                        if let Err(e) = inner.apply_decoded_snapshot(snap) {
                            eprintln!("kvs3-engine: snapshot apply failed: {e}");
                            continue;
                        }
                        inner.control.lock().unwrap().catalog_down_start = None;
                        last_presence_compact = Instant::now();
                        eprintln!("kvs3-engine: catalog delta behind, snapshot reloaded");
                    }
                    Err(e) => {
                        let mut ctrl = inner.control.lock().unwrap();
                        if ctrl.catalog_down_start.is_none() {
                            ctrl.catalog_down_start = Some(Instant::now());
                        }
                        eprintln!("kvs3-engine: snapshot reload failed: {e}");
                    }
                }
            }
            Err(_) => {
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

async fn heartbeat_loop(inner: Arc<EngineInner>) {
    let mut interval = tokio::time::interval(Duration::from_millis(HEARTBEAT_MS));
    interval.tick().await;
    let mut reregister_at = Instant::now() + Duration::from_secs(60);
    loop {
        interval.tick().await;
        if inner.closed.load(Ordering::Relaxed) {
            return;
        }
        let Ok(kvcat) = get_kvcat(&inner) else {
            continue;
        };
        // Real backlog demand for kvcat max-min: queued + inflight bytes over
        // the closest deadline, with EMA as a floor (EF-5).
        let (queued_bytes, min_remaining) = {
            let q = inner.queue.lock().unwrap();
            let now = Instant::now();
            let mut bytes = 0u64;
            let mut min_d: Option<Duration> = None;
            for j in &q.reads {
                bytes = bytes.saturating_add(j.remaining_bytes.max(0.0) as u64);
                let d = j.deadline.saturating_duration_since(now);
                min_d = Some(min_d.map(|m| m.min(d)).unwrap_or(d));
            }
            (bytes, min_d)
        };
        inner
            .budget
            .lock()
            .unwrap()
            .update_read_demand(queued_bytes, min_remaining.map(|d| d.as_secs_f64()));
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
        match kvcat.heartbeat_meta(&inner.cfg.instance_id, &req).await {
            Ok(reply) => {
                let r = reply.resp;
                let now_ms = mono_now_ms();
                inner.budget.lock().unwrap().on_heartbeat_ok_with_link(
                    r.read_grant_bytes_per_s,
                    r.read_link_bytes_per_s,
                    r.read_active_instances,
                    r.write_grant_bytes_per_s,
                    r.write_enabled,
                    now_ms,
                );
                inner.notify_budget.notify_waiters();
                {
                    let mut ctrl = inner.control.lock().unwrap();
                    ctrl.read_enabled = r.read_enabled;
                    ctrl.write_enabled = r.write_enabled;
                    ctrl.catalog_down_start = None;
                }
                inner.budget.lock().unwrap().write_auto_stopped = false;

                // Monitor the weights version file: a change means new weights
                // were loaded locally, so fence until the new epoch matches.
                let wv_path = weights_version_path(&inner);
                let wv_configured = wv_path.is_some();
                let cur_wv = wv_path.as_deref().and_then(read_weights_version);
                let mut spawn_switch = false;
                {
                    let mut ctrl = inner.control.lock().unwrap();
                    let changed_wv = match (&ctrl.last_weights_version, &cur_wv) {
                        (Some(old), Some(cur)) if old != cur => Some((old.clone(), cur.clone())),
                        _ => None,
                    };
                    if let Some((old, cur)) = changed_wv {
                        ctrl.fenced = true;
                        eprintln!(
                            "kvs3-engine: weights_version_file changed {} -> {}; fencing until epoch matches",
                            old, cur
                        );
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
                        // epoch_ok reports whether the epoch WE sent matches the
                        // server. When the server has advanced, r.epoch > local and
                        // epoch_ok is necessarily false; that is the candidate new
                        // epoch, not a stale one. Only a server epoch below our local
                        // committed epoch is stale. A mismatch at equal epoch is
                        // treated as stale only when the server explicitly disagrees.
                        let stale =
                            r.epoch < local_epoch || (r.epoch == local_epoch && !r.epoch_ok);
                        let gen_changed = !r.generation.is_empty()
                            && r.generation != local_gen
                            && (local_gen.is_empty() || r.epoch >= local_epoch);
                        let newer = !stale && (r.epoch > local_epoch || gen_changed);
                        if stale {
                            ctrl.fenced = true;
                            eprintln!(
                                "kvs3-engine: stale epoch {} (local {}) generation '{}' (local '{}') or epoch mismatch; staying fenced",
                                r.epoch, local_epoch, r.generation, local_gen
                            );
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
                                eprintln!(
                                    "kvs3-engine: epoch {} generation '{}' available but switch not permitted ({}); staying fenced",
                                    r.epoch, r.generation, ctrl.switch_last_error
                                );
                            }
                        }
                    }
                }
                if spawn_switch {
                    spawn_switch_task(inner.clone());
                }
                if inner.nh_dirty.swap(false, Ordering::SeqCst) {
                    if let (Ok(s3), Ok(kvcat2)) = (get_s3(&inner), get_kvcat(&inner)) {
                        let ns = inner.ns.read().unwrap().clone();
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
                            eprintln!("kvs3-engine: none_hash re-register failed: {e}");
                            inner.nh_dirty.store(true, Ordering::SeqCst);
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
                let ns = inner.ns.read().unwrap().clone();
                let allow_fallback = !inner.cfg.namespace.weights_epoch.starts_with("fenced");
                if let Err(e) =
                    register_descriptor_for(&inner, &kvcat2, &s3, &ns, allow_fallback, false).await
                {
                    eprintln!("kvs3-engine: periodic re-register failed: {e}");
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
            let mut ctrl = inner.control.lock().unwrap();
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
                    eprintln!("kvs3-engine: discarding stale report response for old ns {ns_id}");
                    continue;
                }
            }
            Err(_) => {
                let mut ctrl = inner.control.lock().unwrap();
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
        let mut ctrl = inner.control.lock().unwrap();
        let orig = dedupe_publish_queue(std::mem::take(&mut ctrl.pending_publishes));
        let (matched, keep, stale) = select_publish_batch_with_drops(orig, &ns_id);
        ctrl.pending_publishes = keep;
        (matched, stale)
    };
    if stale_drops.count > 0 {
        inner.metrics.dropped_publish_stale_ns(stale_drops.count);
        eprintln!(
            "kvs3-engine: dropped {} stale-ns publish(es)",
            stale_drops.count
        );
    }
    if stale_drops.bytes > 0 {
        inner.metrics.add_put_orphan_bytes(stale_drops.bytes);
    }
    let mut all_ok = true;
    if !objs.is_empty() {
        let mut ok = false;
        if let Ok(kvcat) = get_kvcat(inner) {
            ok = tokio::time::timeout(
                Duration::from_millis(2000),
                kvcat.publish(&ns_id, &inner.cfg.instance_id, &objs),
            )
            .await
            .map(|r| r.is_ok())
            .unwrap_or(false);
        }
        if !ok {
            all_ok = false;
            let objs_len = objs.len() as u64;
            let objs_bytes: u64 = objs.iter().map(|o| o.len as u64).sum();
            let same_ns =
                inner.current_ns_id() == ns_id && inner.current_generation() == generation;
            if same_ns {
                let mut ctrl = inner.control.lock().unwrap();
                // The failed batch is older than anything enqueued while the
                // RPC was in flight, so existing queue entries win collisions.
                // Retries are unlimited (no attempt cap/drop).
                let requeue: Vec<(String, ObjMeta)> =
                    objs.into_iter().map(|o| (ns_id.clone(), o)).collect();
                let drops2 =
                    merge_publish_into_with_drops(&mut ctrl.pending_publishes, requeue, false);
                drop(ctrl);
                if drops2.count > 0 {
                    inner.metrics.dropped_publish_queue_full(drops2.count);
                    eprintln!(
                        "kvs3-engine: dropped {} publish(es) (full queue)",
                        drops2.count
                    );
                }
                if drops2.bytes > 0 {
                    inner.metrics.add_put_orphan_bytes(drops2.bytes);
                }
            } else {
                if objs_len > 0 {
                    inner.metrics.dropped_publish_stale_ns(objs_len);
                    eprintln!("kvs3-engine: dropped {objs_len} publish(es) (stale ns)");
                    if objs_bytes > 0 {
                        inner.metrics.add_put_orphan_bytes(objs_bytes);
                    }
                }
            }
        } else if inner.current_ns_id() != ns_id {
            eprintln!("kvs3-engine: publish completed for previous ns {ns_id}");
        }
    }
    // Releases: best-effort async; TTL expiry on kvcat is the safety net.
    let (keys, stale_releases) = {
        let mut ctrl = inner.control.lock().unwrap();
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
        eprintln!("kvs3-engine: dropped {stale_releases} stale-ns release(s)");
    }
    if !keys.is_empty() {
        let mut ok = false;
        if let Ok(kvcat) = get_kvcat(inner) {
            ok = tokio::time::timeout(
                Duration::from_millis(2000),
                kvcat.release(&ns_id, &inner.cfg.instance_id, &keys),
            )
            .await
            .map(|r| r.is_ok())
            .unwrap_or(false);
        }
        if !ok {
            all_ok = false;
            let same_ns =
                inner.current_ns_id() == ns_id && inner.current_generation() == generation;
            if same_ns {
                let mut ctrl = inner.control.lock().unwrap();
                for k in keys {
                    if ctrl.pending_releases.len() < PENDING_RELEASES_CAP {
                        ctrl.pending_releases.push((ns_id.clone(), k));
                    }
                }
            }
        }
    }
    all_ok
}

async fn publish_loop(inner: Arc<EngineInner>) {
    let mut interval = tokio::time::interval(Duration::from_millis(200));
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
            let ctrl = inner.control.lock().unwrap();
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
            let ctrl = inner.control.lock().unwrap();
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
        // Queued expiry and write-not-ready fast-fail also driven from timer,
        // so jobs do not linger even if dispatcher wakes are delayed.
        expire_queued(&inner, Instant::now());
        if !inner.write_gate_ready() {
            let q_puts = inner.queue.lock().unwrap().puts.len();
            if q_puts > 0 {
                fail_queued_puts(&inner, FAIL_SKIPPED);
            }
        }
        // Credentials file refresh (C-2 residual).
        if inner.cfg.credentials_file.is_some() {
            let cur = credentials_file_mtime(&inner.cfg);
            let need = {
                let c = inner.control.lock().unwrap();
                c.creds_mtime_set && c.creds_mtime != cur
            };
            if need {
                match refresh_s3_credentials(&inner) {
                    Ok(_) => eprintln!("kvs3-engine: S3 credentials reloaded from file"),
                    Err(e) => eprintln!("kvs3-engine: S3 credentials reload failed: {e}"),
                }
            }
        }
        inner.budget.lock().unwrap().sample_tick(now_ms);
        inner.notify_budget.notify_waiters();
        {
            let mut p = inner.presence.write().unwrap();
            p.prune_delta();
            p.prune_expired(now_ms);
        }
        let now_s = now_ms as f64 / 1000.0;
        let (need_read, need_write) = {
            let mut br = inner.breaker.lock().unwrap();
            let mut bw = inner.write_breaker.lock().unwrap();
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
            inner.breaker.lock().unwrap().record_probe(now_s2, ok);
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
            inner.write_breaker.lock().unwrap().record_probe(now_s2, ok);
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
        let q_puts = inner.queue.lock().unwrap().puts.len();
        if q_puts > 0 && !write_gate {
            // R2-37: fast-fail queued PUTs when writes are not ready.
            fail_queued_puts(&inner, FAIL_SKIPPED);
        }
        let next: Option<Result<GetJob, PutJob>> = {
            let mut q = inner.queue.lock().unwrap();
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
                        let mut q = inner2.queue.lock().unwrap();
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
                        let mut q = inner2.queue.lock().unwrap();
                        q.active_jobs = q.active_jobs.saturating_sub(1);
                        q.active_puts = q.active_puts.saturating_sub(1);
                    }
                    inner2.notify_job_done.notify_waiters();
                    inner2.notify_dispatcher.notify_one();
                });
            }
            None => {
                let sleep_ms = {
                    let q = inner.queue.lock().unwrap();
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

#[pyclass]
pub struct Engine {
    inner: Arc<EngineInner>,
    runtime: Mutex<Option<tokio::runtime::Runtime>>,
}

impl Engine {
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
        let mut q = self.inner.queue.lock().unwrap();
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
        q.reads.push(GetJob {
            job_id: job,
            slots,
            keys_blob,
            key_offsets,
            pos,
            parents_blob,
            parent_offsets,
            deadline: now + Duration::from_secs_f64(deadline_secs),
            submitted: now,
            remaining_bytes: total_bytes,
        });
        drop(q);
        self.inner.notify_dispatcher.notify_one();
        Ok(())
    }

    fn submit_put_items(
        &self,
        job: u64,
        slots: Vec<i32>,
        keys: Vec<Vec<u8>>,
        meta_items: Vec<PutMetaItem>,
    ) -> PyResult<()> {
        let n = keys.len();
        let job_bytes = (n as u64).saturating_mul(self.inner.row_bytes as u64);
        let max_pending = self.inner.cfg.write_policy.max_pending_bytes;
        {
            let mut b = self.inner.budget.lock().unwrap();
            if max_pending > 0 && b.inflight_write_bytes.saturating_add(job_bytes) > max_pending {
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
                return Ok(());
            }
            b.inflight_write_bytes = b.inflight_write_bytes.saturating_add(job_bytes);
        }
        let now = Instant::now();
        let ns_id = self.inner.current_ns_id();
        let deadline = now + Duration::from_millis(self.inner.cfg.io.put_timeout_ms);
        let mut q = self.inner.queue.lock().unwrap();
        if q.reads.len() + q.puts.len() >= 1024 {
            drop(q);
            {
                let mut b = self.inner.budget.lock().unwrap();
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
            return Ok(());
        }
        {
            let mut p = self.inner.presence.write().unwrap();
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
        drop(q);
        self.inner.notify_dispatcher.notify_one();
        Ok(())
    }

    /// W8: enqueue scratch prefetches for a batch of keys without touching
    /// vLLM primary slots or blocking the calling Python thread. Each key is
    /// reserved as an in-flight cache entry (counted against entries/bytes)
    /// before its async HTTP GET task is spawned.
    fn submit_prefetch_batch(&self, req_id: String, items: Vec<(Vec<u8>, Vec<u8>)>) {
        let inner = &self.inner;
        let handle = inner.rt_handle.lock().unwrap().clone();
        let ns_id = inner.current_ns_id();
        let mut to_spawn: Vec<(Vec<u8>, Vec<u8>, u64, u64)> = Vec::new();
        {
            let mut c = inner.prefetch.lock().unwrap();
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
        let cfg = EngineConfig::parse(cfg_json, row_bytes)
            .map_err(pyo3::exceptions::PyValueError::new_err)?;
        let ns = NsInfo::parse(ns_json).map_err(pyo3::exceptions::PyValueError::new_err)?;
        let mac_key = load_mac_key(&cfg).map_err(pyo3::exceptions::PyValueError::new_err)?;
        let mac_key_derived = mac_key.as_deref().map(kv_mac_key_from_secret);
        let fenced_cfg = cfg.namespace.weights_epoch.starts_with("fenced");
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
            ns: RwLock::new(ns),
            row_bytes,
            presence: RwLock::new(Presence::new()),
            breaker: Mutex::new(Breaker::new(cfg.breaker.clone(), 0.0)),
            write_breaker: Mutex::new(Breaker::new(cfg.breaker.clone(), 0.0)),
            ready: AtomicBool::new(false),
            block: AtomicU32::new(0),
            write_block: AtomicU32::new(0),
            frontier: FrontierState::new(),
            boot_id: random_boot_id(),
            draining: AtomicBool::new(false),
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
            budget: Mutex::new(Budget::new(&cfg, mono_now_ms())),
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
            publish_mu: tokio::sync::Mutex::new(()),
            get_sem: tokio::sync::Semaphore::new(cfg.io.max_inflight_reads.max(1)),
            put_sem: tokio::sync::Semaphore::new(cfg.io.max_inflight_puts.max(1)),
        });
        Ok(Self {
            inner,
            runtime: Mutex::new(None),
        })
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
        let runtime_res: Result<(), String> = py.allow_threads(|| {
            if inner.started.load(Ordering::SeqCst) {
                return Ok(());
            }
            let mut rt_builder = tokio::runtime::Builder::new_multi_thread();
            rt_builder
                .worker_threads(inner.cfg.io.threads.max(1))
                .enable_all()
                .thread_name("kvs3-io");
            if let Some(spec) = &inner.cfg.io.cpu_list {
                if let Ok(cpus) = numa::parse_cpu_list(spec) {
                    let cpus = Arc::new(cpus);
                    rt_builder.on_thread_start(move || {
                        // bind_current_thread logs and counts failures itself.
                        let _ = numa::bind_current_thread(&cpus);
                    });
                }
            }
            let rt = rt_builder.build().map_err(|e| e.to_string())?;
            let handle = rt.handle().clone();
            *inner.rt_handle.lock().unwrap() = Some(handle.clone());
            let region =
                Arc::new(unsafe { SlotRegion::new(region_addr as *mut u8, rows, inner.row_bytes) });
            let region_bytes = rows.saturating_mul(inner.row_bytes);
            if inner.cfg.rdma.resolved_mode != crate::config::TransportMode::Http {
                match rdma::create_transport(&inner.cfg, region_addr, region_bytes) {
                    Some(t) => inner.set_rdma_transport(t),
                    None => {
                        if inner.cfg.rdma.require {
                            *inner.rt_handle.lock().unwrap() = None;
                            rt.shutdown_background();
                            return Err(
                                "rdma.require=true but RDMA transport initialization failed"
                                    .to_string(),
                            );
                        }
                    }
                }
            }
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
        self.inner
            .presence
            .read()
            .unwrap()
            .maybe_present_raw(key, mono_now_ms())
    }

    fn maybe_present_for_write(&self, key: &[u8]) -> bool {
        self.inner
            .presence
            .read()
            .unwrap()
            .maybe_present_for_write_raw(key, mono_now_ms())
    }

    fn is_absent(&self, key: &[u8]) -> bool {
        self.inner
            .presence
            .read()
            .unwrap()
            .is_absent_raw(key, mono_now_ms())
    }

    /// Single-key lookup probe returning bit flags:
    /// bit0 = maybe_present, bit1 = is_absent, bit2 = in_cooldown,
    /// bit3 = tentative claim (present/absent/cooldown take priority).
    /// Uses a stack key id and one presence read lock (zero allocations).
    fn lookup_probe(&self, key: &[u8]) -> u32 {
        let now = mono_now_ms();
        let p = self.inner.presence.read().unwrap();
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
    }

    /// Batch zero-copy presence query: keys is a concatenated bytes blob and
    /// offsets has n+1 monotonic offsets with offsets[n] == keys.len().
    fn present_flags_packed<'py>(
        &self,
        py: Python<'py>,
        keys: &Bound<'_, PyBytes>,
        offsets: Vec<u32>,
    ) -> PyResult<Bound<'py, PyBytes>> {
        let blob = keys.as_bytes();
        let now = mono_now_ms();
        let p = self.inner.presence.read().unwrap();
        let out = packed_present_flags(&p, blob, &offsets, now, false)
            .map_err(pyo3::exceptions::PyValueError::new_err)?;
        drop(p);
        Ok(PyBytes::new(py, &out))
    }

    fn maybe_present_for_write_packed<'py>(
        &self,
        py: Python<'py>,
        keys: &Bound<'_, PyBytes>,
        offsets: Vec<u32>,
    ) -> PyResult<Bound<'py, PyBytes>> {
        let blob = keys.as_bytes();
        let now = mono_now_ms();
        let p = self.inner.presence.read().unwrap();
        let out = packed_present_flags(&p, blob, &offsets, now, true)
            .map_err(pyo3::exceptions::PyValueError::new_err)?;
        drop(p);
        Ok(PyBytes::new(py, &out))
    }

    fn is_absent_packed<'py>(
        &self,
        py: Python<'py>,
        keys: &Bound<'_, PyBytes>,
        offsets: Vec<u32>,
    ) -> PyResult<Bound<'py, PyBytes>> {
        let blob = keys.as_bytes();
        let now = mono_now_ms();
        let p = self.inner.presence.read().unwrap();
        let out = packed_absent_flags(&p, blob, &offsets, now)
            .map_err(pyo3::exceptions::PyValueError::new_err)?;
        drop(p);
        Ok(PyBytes::new(py, &out))
    }

    fn contiguous_present_packed(
        &self,
        keys: &Bound<'_, PyBytes>,
        offsets: Vec<u32>,
        start: usize,
    ) -> PyResult<usize> {
        let blob = keys.as_bytes();
        let now = mono_now_ms();
        let p = self.inner.presence.read().unwrap();
        let count = packed_contiguous_present(&p, blob, &offsets, start, now)
            .map_err(pyo3::exceptions::PyValueError::new_err)?;
        Ok(count)
    }

    fn mark_absent_packed(
        &self,
        _py: Python<'_>,
        keys: &Bound<'_, PyBytes>,
        offsets: Vec<u32>,
    ) -> PyResult<()> {
        let blob = keys.as_bytes();
        let n = validate_packed_offsets(blob.len(), &offsets)
            .map_err(pyo3::exceptions::PyValueError::new_err)?;
        for i in 0..n {
            let seg = &blob[offsets[i] as usize..offsets[i + 1] as usize];
            self.inner.mark_absent_raw_key(seg, "404", false);
        }
        Ok(())
    }

    fn note_frontier_packed(
        &self,
        keys: &Bound<'_, PyBytes>,
        offsets: Vec<u32>,
        req_tag: &str,
    ) -> PyResult<()> {
        let blob = keys.as_bytes();
        let n = validate_packed_offsets(blob.len(), &offsets)
            .map_err(pyo3::exceptions::PyValueError::new_err)?;
        for i in 0..n {
            let seg = &blob[offsets[i] as usize..offsets[i + 1] as usize];
            self.inner.note_frontier_raw(seg, req_tag);
        }
        Ok(())
    }

    fn contiguous_present(&self, keys: Vec<Vec<u8>>, start: usize) -> usize {
        let now = mono_now_ms();
        let p = self.inner.presence.read().unwrap();
        let mut count = 0;
        for k in keys.iter().skip(start) {
            if !p.maybe_present_raw(k, now) {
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
        self.inner.try_take_write_bytes(bytes)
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
        self.enqueue_get(
            job,
            slots,
            keys_blob,
            key_offsets,
            pos_full,
            parents_blob,
            parent_offsets,
            prio_bytes,
            deadline_s,
        )
    }

    #[allow(clippy::too_many_arguments)]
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
        self.enqueue_get(
            job,
            slots,
            kb.to_vec(),
            keys_offsets,
            pos,
            pb.to_vec(),
            parents_offsets,
            prio_bytes,
            deadline_s,
        )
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
    }

    /// W8 best-effort cleanup for finished requests: drop any in-flight or
    /// ready prefetch entries tagged with req_id.
    fn clear_prefetch(&self, req_id: String) {
        self.inner.prefetch.lock().unwrap().clear_req(&req_id);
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
        self.submit_put_items(job, slots, keys, meta_items)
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
        self.submit_put_items(job, slots, keys_owned, meta_items)
    }

    fn poll(&self) -> Vec<Completion> {
        let mut q = self.inner.completions.lock().unwrap();
        q.drain(..).map(Completion::from).collect()
    }

    fn released_tokens(&self) -> Vec<u64> {
        self.inner.take_ready_rdma_releases()
    }

    fn mark_absent(&self, keys: Vec<Vec<u8>>) {
        for key in &keys {
            self.inner.mark_absent_raw_key(key, "404", false);
        }
    }

    fn verify_nonehash(&self, nh: &[u8]) {
        if nh.is_empty() {
            self.inner.set_block_bit(BLOCK_NONE_HASH, true);
            return;
        }
        let fp = sha256_hex(nh);
        let ns = self.inner.ns.write().unwrap();
        match ns.none_hash_fp() {
            Some(existing) => {
                if existing != fp {
                    // R2-06: mismatch keeps the NONE_HASH bit only, warns and
                    // exports a gauge; existing fp is never overwritten.
                    self.inner.set_block_bit(BLOCK_NONE_HASH, true);
                    let mut ctrl = self.inner.control.lock().unwrap();
                    if !ctrl.none_hash_mismatch {
                        ctrl.none_hash_mismatch = true;
                        self.inner.metrics.verify_fail("none_hash_mismatch");
                        eprintln!(
                            "kvs3-engine: WARNING none_hash mismatch for ns {} (kept blocked; existing fp != new fp)",
                            ns.ns_id
                        );
                    }
                } else {
                    {
                        let mut ctrl = self.inner.control.lock().unwrap();
                        ctrl.none_hash_mismatch = false;
                    }
                    self.inner.set_block_bit(BLOCK_NONE_HASH, false);
                }
            }
            None => {
                drop(ns);
                let mut ns = self.inner.ns.write().unwrap();
                ns.set_none_hash_fp(&fp);
                self.inner.nh_dirty.store(true, Ordering::SeqCst);
            }
        }
    }

    fn note_frontier(&self, keys: Vec<Vec<u8>>, req_tag: &str) {
        for key in &keys {
            self.inner.note_frontier_raw(key, req_tag);
        }
    }

    fn frontier_count(&self, key: &[u8]) -> u32 {
        match frontier::raw36(key) {
            Some(raw) => self.inner.frontier.count(&raw),
            None => 0,
        }
    }

    /// CS-01 / AV-01 reason bitmap setter from Python. Only the weight and
    /// fenced names are exposed; anything else is a ValueError.
    fn set_block(&self, name: &str, on: bool) -> PyResult<()> {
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
    }

    fn drain(&self, py: Python<'_>, cancel_queued: bool) {
        let inner = self.inner.clone();
        py.allow_threads(move || {
            inner.draining.store(true, Ordering::SeqCst);
            inner.clear_prefetch_cache();
            if cancel_queued {
                fail_queued_reads(&inner, FAIL_CANCELLED);
                fail_queued_puts(&inner, FAIL_CANCELLED);
            }
            // Wait until every active job has finished or cancelled. Jobs are
            // bounded by their own deadlines; never return with in-flight slot I/O.
            let handle = inner.rt_handle.lock().unwrap().clone();
            if let Some(handle) = handle {
                handle.block_on(async {
                    let mut last_log = Instant::now();
                    loop {
                        if inner.queue.lock().unwrap().active_jobs == 0 {
                            break;
                        }
                        if last_log.elapsed() >= Duration::from_secs(1) {
                            eprintln!(
                                "kvs3-engine: drain waiting for {} active job(s)",
                                inner.queue.lock().unwrap().active_jobs
                            );
                            last_log = Instant::now();
                        }
                        let _ = tokio::time::timeout(
                            Duration::from_millis(20),
                            inner.notify_job_done.notified(),
                        )
                        .await;
                    }
                });
            }
            inner.draining.store(false, Ordering::SeqCst);
        });
    }

    fn await_releases(&self, py: Python<'_>) {
        let inner = self.inner.clone();
        py.allow_threads(move || {
            inner.await_rdma_releases();
        });
    }

    /// Called after drain when weights_epoch=fenced. Records the epoch/gen
    /// observed at fence time; switching only happens when a newer epoch is
    /// observed later (not sticky) — R2-28. Compatible with the existing
    /// Python drain_jobs() call order.
    fn fence(&self) {
        let mut c = self.inner.control.lock().unwrap();
        c.drain_counter = c.drain_counter.saturating_add(1);
        c.fenced = true;
        c.drained_for = Some((c.observed_epoch, c.observed_generation.clone()));
    }

    /// Explicit confirmation after weights were loaded/reloaded: allow the
    /// switch to (epoch, generation) without waiting for another heartbeat.
    #[pyo3(signature = (epoch, generation=None))]
    fn fence_for_epoch(&self, epoch: u64, generation: Option<&str>) {
        let mut c = self.inner.control.lock().unwrap();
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
        drop(c);
        self.inner.notify_dispatcher.notify_one();
    }

    fn observed_epoch(&self) -> (u64, String) {
        let c = self.inner.control.lock().unwrap();
        (c.observed_epoch, c.observed_generation.clone())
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
        let runtime = &self.runtime;
        py.allow_threads(move || {
            if inner.closed.swap(true, Ordering::SeqCst) {
                return;
            }
            inner.draining.store(true, Ordering::SeqCst);
            inner.clear_prefetch_cache();
            fail_queued_reads(&inner, FAIL_CANCELLED);
            fail_queued_puts(&inner, FAIL_CANCELLED);
            let handle = inner.rt_handle.lock().unwrap().clone();
            if let Some(handle) = handle {
                handle.block_on(async {
                    loop {
                        if inner.queue.lock().unwrap().active_jobs == 0 {
                            break;
                        }
                        let _ = tokio::time::timeout(
                            Duration::from_millis(20),
                            inner.notify_job_done.notified(),
                        )
                        .await;
                    }
                });
                // Best-effort bounded flush of pending publishes/releases;
                // anything not flushed stays in the bounded pending queues.
                let _ = handle.block_on(async {
                    tokio::time::timeout(Duration::from_secs(1), flush_pending_publishes(&inner))
                        .await
                });
                let pending = {
                    let c = inner.control.lock().unwrap();
                    (c.pending_publishes.len(), c.pending_releases.len())
                };
                if pending.0 > 0 || pending.1 > 0 {
                    eprintln!(
                        "kvs3-engine: close with {} pending publish(es), {} pending release(s)",
                        pending.0, pending.1
                    );
                }
            }
            inner.clear_rdma_transport();
            *inner.slot_region.write().unwrap() = None;
            *inner.rt_handle.lock().unwrap() = None;
            let rt = runtime.lock().unwrap().take();
            if let Some(rt) = rt {
                rt.shutdown_timeout(Duration::from_secs(2));
            }
        });
    }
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
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvs3_common::proto::Snapshot;
    use kvs3_common::s3::sigv4::Credentials;
    use kvs3_common::s3::GetSpec;
    use kvs3_common::snapfmt::encode_snapshot_binary;
    use serde_json::{json, Value};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    fn offload_key(i: u8) -> Vec<u8> {
        let mut v: Vec<u8> = (0..32).map(|j| i.wrapping_add(j as u8)).collect();
        v.extend_from_slice(&(i as u32).to_be_bytes());
        v
    }

    fn base_cfg() -> Value {
        json!({
            "endpoints": ["http://127.0.0.1:1"],
            "bucket": "kv-test-bucket",
            "region": "us-east-1",
            "catalog_url": "http://127.0.0.1:2",
            "catalog_meta_bucket": "kvcat-meta",
            "startup_probe": "warn",
            "instance_id": "inst-1",
            "namespace": {
                "model_fp": "aa",
                "hash_algo": "sha256_cbor",
                "weights_epoch": "static"
            },
            "io": {
                "threads": 1,
                "max_inflight_reads": 4,
                "max_inflight_puts": 2,
                "get_timeout_ms": 200,
                "put_timeout_ms": 300,
                "link_bytes_per_s": 1_000_000,
                "fleet_size": 1
            },
            "breaker": {"error_rate": 0.05, "p99_s": 2.0, "open_s": 30.0},
            "write_policy": {
                "static_rate_bytes_s": 1000,
                "max_pending_bytes": 1_000_000,
                "write_burst_bytes": 1_000_000
            },
            "row_bytes": 8,
            "tokens_per_chunk": 1,
            "tp_size": 1
        })
    }

    fn make_engine_v(cfg: Value) -> Engine {
        let we = cfg["namespace"]["weights_epoch"]
            .as_str()
            .unwrap_or("static");
        let ns = json!({
            "ns_id": "ns-placeholder",
            "fields": {
                "model_fp": "aa",
                "hash_algo": "sha256_cbor",
                "weights_epoch": we
            }
        });
        Engine::new(&cfg.to_string(), &ns.to_string(), 8).unwrap()
    }

    fn make_engine() -> Engine {
        make_engine_v(base_cfg())
    }

    fn make_put_job(inner: &Arc<EngineInner>, keys: Vec<Vec<u8>>) -> PutJob {
        let n = keys.len();
        let now = Instant::now();
        PutJob {
            job_id: 11,
            slots: (0..n as i32).collect(),
            keys,
            meta: (0..n)
                .map(|i| PutMetaItem {
                    key: PutMetaStr::from_text(""),
                    pos: i as u32,
                    parent: PutMetaStr::from_text("-"),
                    class: PutMetaStr::from_text("auto"),
                })
                .collect(),
            ns_id: inner.current_ns_id(),
            deadline: now + Duration::from_secs(1),
            submitted: now,
        }
    }

    fn make_put_job_classes(
        inner: &Arc<EngineInner>,
        keys: Vec<Vec<u8>>,
        classes: &[&str],
    ) -> PutJob {
        let mut job = make_put_job(inner, keys);
        assert_eq!(job.meta.len(), classes.len());
        for (i, class) in classes.iter().enumerate() {
            job.meta[i].class = PutMetaStr::from_text(class);
        }
        job
    }

    fn make_get_job(inner: &Arc<EngineInner>, keys: Vec<Vec<u8>>) -> GetJob {
        let n = keys.len();
        let now = Instant::now();
        let (keys_blob, key_offsets) = pack_keys(keys);
        let (parents_blob, parent_offsets) = pack_keys(vec![Vec::new(); n]);
        GetJob {
            job_id: 5,
            slots: (0..n as i32).collect(),
            keys_blob,
            key_offsets,
            pos: (0..n as u32).collect(),
            parents_blob,
            parent_offsets,
            deadline: now + Duration::from_secs(5),
            submitted: now,
            remaining_bytes: (n * inner.row_bytes) as f64,
        }
    }

    #[derive(Clone)]
    struct ReqRecord {
        method: String,
        path: String,
        body: Vec<u8>,
    }

    async fn read_http_request(s: &mut TcpStream) -> Vec<u8> {
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let mut need: Option<usize> = None;
        loop {
            let n: usize = s.read(&mut tmp).await.unwrap_or_default();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if need.is_none() {
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]);
                    let cl = head
                        .lines()
                        .find_map(|l| {
                            let lower = l.to_ascii_lowercase();
                            lower
                                .split_once(':')
                                .filter(|(k, _)| k.trim() == "content-length")
                                .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    need = Some(pos + 4 + cl);
                }
            }
            if let Some(total) = need {
                if buf.len() >= total {
                    break;
                }
            }
            if buf.len() > 2_000_000 {
                break;
            }
        }
        buf
    }

    async fn spawn_http_server<F>(handler: F) -> (String, Arc<Mutex<Vec<ReqRecord>>>)
    where
        F: Fn(&ReqRecord) -> (u16, Vec<u8>) + Send + Sync + 'static,
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let handler = Arc::new(handler);
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else {
                    break;
                };
                let handler = handler.clone();
                let seen = seen2.clone();
                tokio::spawn(async move {
                    let bytes = read_http_request(&mut s).await;
                    let text = String::from_utf8_lossy(&bytes);
                    let first = text.lines().next().unwrap_or("");
                    let mut parts = first.split(' ');
                    let method = parts.next().unwrap_or("").to_string();
                    let path = parts.next().unwrap_or("").to_string();
                    let body_len = bytes
                        .windows(4)
                        .position(|w| w == b"\r\n\r\n")
                        .map(|p| p + 4)
                        .unwrap_or(bytes.len());
                    let body = bytes[body_len.min(bytes.len())..].to_vec();
                    let rec = ReqRecord { method, path, body };
                    seen.lock().unwrap().push(rec.clone());
                    let (status, resp) = handler(&rec);
                    let reason = match status {
                        200 => "OK",
                        404 => "Not Found",
                        409 => "Conflict",
                        410 => "Gone",
                        500 => "Internal Server Error",
                        _ => "Status",
                    };
                    let head = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        resp.len()
                    );
                    let _ = s.write_all(head.as_bytes()).await;
                    let _ = s.write_all(&resp).await;
                });
            }
        });
        (format!("http://{addr}"), seen)
    }

    fn ns_from_path(path: &str, marker: &str) -> String {
        // /v1/ns/<ns>/<marker>
        let parts: Vec<&str> = path.split('/').collect();
        if parts.len() >= 5 && parts[4] == marker {
            parts.get(3).unwrap_or(&"").to_string()
        } else {
            String::new()
        }
    }

    fn s3_creds() -> Credentials {
        Credentials {
            access_key_id: "ak".into(),
            secret_access_key: "sk".into(),
            session_token: None,
        }
    }

    async fn spawn_hanging_server() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = s.read(&mut buf).await;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                });
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn s3_http_config_uses_io_limits() {
        let cfg = EngineConfig::parse(&base_cfg().to_string(), 8).unwrap();
        let hc = s3_http_config(&cfg);
        assert!(hc.max_idle_per_host >= cfg.io.max_inflight_reads + cfg.io.max_inflight_puts);
        assert!(hc.max_idle_per_host >= 6);
        assert_eq!(hc.max_hosts, hc.max_idle_per_host);
        assert!(hc.read_timeout >= Duration::from_millis(100));
        assert_eq!(
            hc.read_timeout,
            Duration::from_millis(cfg.io.get_timeout_ms)
        );
        assert_eq!(
            hc.write_timeout,
            Duration::from_millis(cfg.io.put_timeout_ms)
        );
        assert!(hc.connect_timeout <= Duration::from_secs(3));
        assert!(hc.keepalive);
        // io.connections is respected when it exceeds the inflight need.
        let mut cfg2 = cfg.clone();
        cfg2.io.connections = 64;
        let hc2 = s3_http_config(&cfg2);
        assert_eq!(hc2.max_idle_per_host, 64);
        // ...but never smaller than max_inflight_reads + max_inflight_puts.
        let mut cfg3 = cfg.clone();
        cfg3.io.connections = 1;
        cfg3.io.max_inflight_reads = 32;
        cfg3.io.max_inflight_puts = 3;
        let hc3 = s3_http_config(&cfg3);
        assert_eq!(hc3.max_idle_per_host, 35);
    }

    #[tokio::test]
    async fn store_timeout_is_transient_and_counts_into_breakers() {
        let hang = spawn_hanging_server().await;
        let (kv_url, _seen) = spawn_http_server(|req| {
            if req.path.contains("/claim") {
                (200, br#"{"results":["granted"]}"#.to_vec())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        // GET timeout -> FAIL_TRANSIENT + read breaker error.
        let mut cfg = base_cfg();
        cfg["io"]["get_timeout_ms"] = json!(100);
        cfg["io"]["put_timeout_ms"] = json!(200);
        let engine = make_engine_v(cfg);
        let inner = engine.inner.clone();
        inner.ready.store(true, Ordering::SeqCst);
        let hc = s3_http_config(&inner.cfg);
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::with_http_config(
            vec![hang.clone()],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
            hc,
        )));
        let mut buf = vec![0u8; 8];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        let job = make_get_job(&inner, vec![offload_key(1)]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_TRANSIENT]);
        {
            let b = inner.budget.lock().unwrap();
            assert_eq!(b.inflight_read_bytes, 0);
            assert_eq!(b.window_bytes(), 0.0);
        }
        let now_s = mono_now_ms() as f64 / 1000.0;
        assert!(inner.breaker.lock().unwrap().window_counts(now_s).1 >= 1);

        // PUT timeout -> transient failure and write breaker error.
        let engine2 = make_engine_v({
            let mut c = base_cfg();
            c["io"]["get_timeout_ms"] = json!(100);
            c["io"]["put_timeout_ms"] = json!(250);
            c
        });
        let inner2 = engine2.inner.clone();
        inner2.ready.store(true, Ordering::SeqCst);
        let hc2 = s3_http_config(&inner2.cfg);
        {
            let mut c = inner2.control.lock().unwrap();
            c.kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
            c.s3 = Some(Arc::new(S3Store::with_http_config(
                vec![hang],
                "kv-test-bucket",
                "us-east-1",
                s3_creds(),
                hc2,
            )));
        }
        let mut buf2 = vec![0u8; 8];
        let region2 = Arc::new(unsafe { SlotRegion::new(buf2.as_mut_ptr(), 1, 8) });
        *inner2.slot_region.write().unwrap() = Some(region2);
        let job2 = make_put_job(&inner2, vec![offload_key(1)]);
        let comp2 = put::run_put_job(inner2.clone(), job2).await;
        assert!(
            comp2.failures == vec![FAIL_TRANSIENT] || comp2.failures == vec![FAIL_CANCELLED],
            "unexpected {:?}",
            comp2.failures
        );
        let now_s2 = mono_now_ms() as f64 / 1000.0;
        assert!(inner2.write_breaker.lock().unwrap().window_counts(now_s2).1 >= 1);
    }

    #[test]
    fn build_id_is_exported() {
        let id = __build_id__();
        assert!(!id.is_empty());
        assert_ne!(id, "unknown");
    }

    fn typed_meta(
        keys: &[Vec<u8>],
        pos: &[u32],
        parents: &[Vec<u8>],
        class: &str,
    ) -> Vec<PutMetaItem> {
        (0..keys.len())
            .map(|i| typed_put_meta_item(i, &keys[i], pos[i], &parents[i], class).unwrap())
            .collect()
    }

    #[test]
    fn submit_put_typed_matches_legacy_json_meta_and_validates() {
        let engine = make_engine();
        let k0 = offload_key(1);
        let k1 = offload_key(2);
        let kid0 = key_id_string(&k0).unwrap();
        let kid1 = key_id_string(&k1).unwrap();
        let legacy_meta = json!([
            {"key": kid0, "pos": 4, "parent": "-", "class": "shared"},
            {"key": kid1, "pos": 8, "parent": kid0, "class": "shared"},
        ])
        .to_string();
        engine
            .submit_put(1, vec![0, 1], vec![k0.clone(), k1.clone()], &legacy_meta)
            .unwrap();
        let keys = vec![k0.clone(), k1.clone()];
        let meta = typed_meta(&keys, &[4, 8], &[Vec::new(), k0.clone()], "shared");
        engine.submit_put_items(2, vec![0, 1], keys, meta).unwrap();
        {
            let q = engine.inner.queue.lock().unwrap();
            let legacy = &q.puts[0];
            let typed = &q.puts[1];
            assert_eq!(legacy.meta.len(), 2);
            assert_eq!(typed.meta, legacy.meta);
            assert_eq!(typed.meta[0].parent.as_str(), "-");
            assert_eq!(typed.meta[1].parent.as_str(), kid0);
            assert_eq!(typed.meta[0].key.as_str(), kid0);
            assert_eq!(typed.meta[1].key.as_str(), kid1);
        }
        // Default class/parent behavior matches legacy omitted fields.
        let keys0 = [k0.clone()];
        let meta3 = typed_meta(&keys0, &[4], &[Vec::new()], "auto");
        engine
            .submit_put_items(3, vec![0], vec![k0.clone()], meta3)
            .unwrap();
        engine
            .submit_put(
                4,
                vec![0],
                vec![k0.clone()],
                &json!([{"key": kid0, "pos": 4}]).to_string(),
            )
            .unwrap();
        {
            let q = engine.inner.queue.lock().unwrap();
            assert_eq!(q.puts[2].meta, q.puts[3].meta);
        }
        // Length mismatches are rejected by the shared validator.
        assert!(validate_typed_put_lengths(2, 1, 1, 1).is_err());
        assert!(validate_typed_put_lengths(1, 2, 1, 1).is_err());
        assert!(validate_typed_put_lengths(1, 1, 2, 1).is_err());
        assert!(validate_typed_put_lengths(1, 1, 1, 1).is_ok());
        // Invalid non-empty parent key is rejected (Python raises before submit).
        assert!(typed_put_meta_item(0, &k0, 4, b"bad", "shared").is_err());
        // Class values longer than the inline cap spill to heap losslessly.
        let long_class = "x".repeat(META_INLINE_CAP + 10);
        let long_item = typed_put_meta_item(0, &k0, 4, b"", &long_class).unwrap();
        assert!(matches!(long_item.class, PutMetaStr::Heap(_)));
        assert_eq!(long_item.class.as_str(), long_class);
        // Invalid main key matches legacy behavior: empty meta key, raw key
        // still fails with FAIL_LOCAL in run_put_job.
        let bad_keys = vec![b"bad".to_vec()];
        let bad_meta = typed_meta(&bad_keys, &[4], &[Vec::new()], "shared");
        engine
            .submit_put_items(9, vec![0], bad_keys, bad_meta)
            .unwrap();
        let job = {
            let mut q = engine.inner.queue.lock().unwrap();
            let typed = q.puts.pop_back().unwrap();
            assert!(typed.meta[0].key.is_empty());
            assert_eq!(typed.meta[0].parent.as_str(), "-");
            typed
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            engine.inner.ready.store(true, Ordering::SeqCst);
            let comp = put::run_put_job(engine.inner.clone(), job).await;
            assert_eq!(comp.failures, vec![FAIL_LOCAL]);
        });
    }

    #[test]
    fn submit_get_packed_layout_and_equivalence() {
        let k0 = offload_key(1);
        let k1 = offload_key(2);
        let n0 = k0.len() as u32;
        let n1 = k1.len() as u32;
        // Empty offsets and layouts.
        let mut kb = k0.clone();
        kb.extend_from_slice(&k1);
        let ko = vec![0u32, n0, n0 + n1];
        let pb = k0.clone();
        assert_eq!(
            validate_get_packed_layout(2, 2, kb.len(), &ko, pb.len(), &[0, n0, n0]),
            Ok(2)
        );
        assert!(validate_get_packed_layout(1, 2, kb.len(), &ko, pb.len(), &[0, n0, n0]).is_err());
        assert!(validate_get_packed_layout(2, 1, kb.len(), &ko, pb.len(), &[0, n0, n0]).is_err());
        assert!(validate_get_packed_layout(2, 2, kb.len(), &ko, pb.len(), &[0, n0]).is_err());
        assert!(
            validate_get_packed_layout(2, 2, kb.len(), &[1, n0, n0 + n1], 0, &[0, 0, 0]).is_err()
        );
        assert!(validate_get_packed_layout(2, 2, kb.len(), &ko, 5, &[0, 5]).is_err());
        // Empty parent arena: all parent slices are zero-length.
        let engine = make_engine();
        engine
            .submit_get(
                10,
                vec![3, 4],
                vec![k0.clone(), k1.clone()],
                vec![4, 8],
                vec![k0.clone(), Vec::new()],
                0,
                2.0,
            )
            .unwrap();
        engine
            .enqueue_get(
                11,
                vec![3, 4],
                kb.clone(),
                ko.clone(),
                vec![4, 8],
                Vec::new(),
                vec![0, 0, 0],
                0,
                2.0,
            )
            .unwrap();
        {
            let q = engine.inner.queue.lock().unwrap();
            let legacy = &q.reads[0];
            let packed = &q.reads[1];
            assert_eq!(legacy.len(), 2);
            assert_eq!(packed.len(), 2);
            assert_eq!(packed.key(0), k0.as_slice());
            assert_eq!(packed.key(1), k1.as_slice());
            assert_eq!(legacy.parent(0), k0.as_slice());
            assert!(legacy.parent(1).is_empty());
            assert!(packed.parent(0).is_empty());
            assert!(packed.parent(1).is_empty());
            assert_eq!(legacy.slots, packed.slots);
            assert_eq!(legacy.pos, packed.pos);
            assert_eq!(legacy.remaining_bytes, packed.remaining_bytes);
            // Out-of-range indices are defensively empty.
            assert!(packed.key(9).is_empty());
            assert!(packed.parent(9).is_empty());
        }
        // Non-empty packed parent matches the legacy packed form.
        engine
            .enqueue_get(
                12,
                vec![0],
                k1.clone(),
                vec![0, n1],
                vec![8],
                k0.clone(),
                vec![0, n0],
                64,
                1.0,
            )
            .unwrap();
        {
            let q = engine.inner.queue.lock().unwrap();
            let packed = q.reads.last().unwrap();
            assert_eq!(packed.parent(0), k0.as_slice());
            assert_eq!(packed.key(0), k1.as_slice());
        }
    }

    #[test]
    fn packed_offsets_validation() {
        assert_eq!(validate_packed_offsets(6, &[0, 2, 6]).unwrap(), 2);
        assert_eq!(validate_packed_offsets(0, &[0]).unwrap(), 0);
        assert!(validate_packed_offsets(6, &[]).is_err());
        assert!(validate_packed_offsets(6, &[1, 6]).is_err());
        assert!(validate_packed_offsets(6, &[0, 5, 4, 6]).is_err());
        assert!(validate_packed_offsets(6, &[0, 5]).is_err());
        assert!(validate_packed_offsets(6, &[0, 7]).is_err());
    }

    #[test]
    fn packed_presence_flags_and_contiguous() {
        let k0 = offload_key(1);
        let k1 = offload_key(2);
        let k2 = offload_key(3);
        let kid0 = key_id_string(&k0).unwrap();
        let kid1 = key_id_string(&k1).unwrap();
        let kid2 = key_id_string(&k2).unwrap();
        let mut p = Presence::new();
        p.apply_add(&kid0, 1);
        p.mark_absent(&kid1, 2, 10);
        let mut blob = k0.clone();
        blob.extend_from_slice(&k1);
        let off2 = vec![0u32, k0.len() as u32, blob.len() as u32];
        assert_eq!(
            packed_present_flags(&p, &blob, &off2, 20, false).unwrap(),
            vec![1, 0]
        );
        assert_eq!(
            packed_present_flags(&p, &blob, &off2, 20, true).unwrap(),
            vec![1, 0]
        );
        assert_eq!(
            packed_absent_flags(&p, &blob, &off2, 20).unwrap(),
            vec![0, 1]
        );
        // pending write counts only for write-side queries.
        p.add_pending_write(&kid1);
        assert_eq!(
            packed_present_flags(&p, &blob, &off2, 20, false).unwrap(),
            vec![1, 0]
        );
        assert_eq!(
            packed_present_flags(&p, &blob, &off2, 20, true).unwrap(),
            vec![1, 1]
        );
        assert_eq!(
            packed_contiguous_present(&p, &blob, &off2, 0, 20).unwrap(),
            1
        );
        assert_eq!(
            packed_contiguous_present(&p, &blob, &off2, 1, 20).unwrap(),
            0
        );
        // Three keys contiguous from 0.
        let mut blob3 = blob.clone();
        blob3.extend_from_slice(&k2);
        let off3 = vec![
            0u32,
            k0.len() as u32,
            (k0.len() + k1.len()) as u32,
            blob3.len() as u32,
        ];
        p.apply_add(&kid1, 3);
        p.apply_add(&kid2, 4);
        assert_eq!(
            packed_contiguous_present(&p, &blob3, &off3, 0, 20).unwrap(),
            3
        );
        // Invalid offsets return Err (mapped to PyValueError at FFI).
        assert!(packed_present_flags(&p, &blob3, &off3[..2], 20, false).is_err());
        assert!(packed_absent_flags(&p, &blob3, &[0, 999], 20).is_err());
        assert!(packed_contiguous_present(&p, &blob3, &[1, 2], 0, 20).is_err());
        // Existing single-key APIs still work with stack formatting.
        let engine = make_engine();
        {
            let mut pr = engine.inner.presence.write().unwrap();
            pr.apply_add(&kid0, 1);
        }
        assert!(engine.maybe_present(&k0));
        assert!(engine.maybe_present_for_write(&k0));
        assert!(!engine.is_absent(&k0));
        engine.mark_absent(vec![k0.clone()]);
        assert!(engine.is_absent(&k0));
        engine.note_frontier(vec![k0.clone()], "req");
        assert_eq!(engine.frontier_count(&k0), 1);
        assert_eq!(engine.inner.frontier.len(), 1);
    }

    #[test]
    fn can_switch_requires_drain_after_new_epoch_and_version_confirmation() {
        // Drained at epoch 1, target epoch 2: unrelated sleep+reset+bump must
        // not switch (R2-28).
        let drained_old = Some((1u64, "g1".to_string()));
        assert!(!can_switch_to_target(2, "g2", &drained_old, false, true));
        let drained_new = Some((2u64, "g2".to_string()));
        assert!(can_switch_to_target(2, "g2", &drained_new, false, true));
        // Generation mismatch on the same epoch is not a match.
        assert!(!can_switch_to_target(2, "g3", &drained_new, false, true));
        // With weights_version_file configured, version must confirm.
        let some = Some((1u64, "g1".to_string()));
        assert!(!can_switch_to_target(2, "g2", &some, true, false));
        assert!(can_switch_to_target(2, "g2", &some, true, true));
        assert!(!can_switch_to_target(2, "g2", &None, true, true));
    }

    #[test]
    fn fence_records_observed_epoch_and_is_not_sticky() {
        let mut cfg = base_cfg();
        cfg["namespace"]["weights_epoch"] = json!("fenced");
        let engine = make_engine_v(cfg);
        {
            let mut c = engine.inner.control.lock().unwrap();
            c.observed_epoch = 1;
            c.observed_generation = "g1".into();
            c.local_epoch = 1;
            c.local_generation = "g1".into();
            c.fenced = true;
        }
        engine.fence();
        {
            let c = engine.inner.control.lock().unwrap();
            assert!(c.fenced);
            assert_eq!(c.drained_for, Some((1, "g1".to_string())));
            assert_eq!(c.drain_counter, 1);
        }
        // New epoch observed after the drain is not permitted yet.
        let c = engine.inner.control.lock().unwrap();
        assert!(!can_switch_to_target(2, "g2", &c.drained_for, false, true));
        drop(c);
        engine.fence_for_epoch(2, Some("g2"));
        {
            let c = engine.inner.control.lock().unwrap();
            assert_eq!(c.drained_for, Some((2, "g2".to_string())));
            assert!(can_switch_to_target(2, "g2", &c.drained_for, false, true));
        }
        assert_eq!(engine.observed_epoch(), (2, "g2".to_string()));
    }

    #[test]
    fn stats_map_exports_operator_gauges() {
        let engine = make_engine();
        let stats = engine.inner.stats_map();
        for key in [
            "breaker_state",
            "breaker_write_state",
            "fenced",
            "miss_only",
            "none_hash_mismatch",
            "read_enabled",
            "write_enabled",
            "ready",
            "mac_enabled",
            "config_error",
            "switch_pending",
            "switch_attempts",
            "frontier_counts_len",
            "pending_publishes_len",
            "pending_releases_len",
            "report_buf_access_len",
            "report_access_dropped",
            "report_buf_absent_len",
            "report_buf_corrupt_len",
            "report_buf_frontier_len",
            "key_cooldown",
            "numa_bind_failures",
            "read_demand_bytes_per_s",
            "queued_read_bytes",
            "write_budget_denied",
            "write_budget_refunded_bytes",
            "write_budget_enforced",
            "presence_adds_len",
            "presence_removes_len",
            "presence_tentative_len",
            "dropped_publishes_stale_ns",
            "dropped_publishes_queue_full",
            "put_attempts",
            "put_attempt_bytes",
            "put_orphan_bytes",
            "put_physical_wa",
            "put_temp_objects",
            "put_durable_objects",
        ] {
            assert!(stats.contains_key(key), "missing stats key {key}");
        }
        assert_eq!(stats.get("put_physical_wa"), Some(&0.0));
    }

    #[test]
    fn verify_nonehash_mismatch_keeps_miss_only_and_exports_gauge() {
        let engine = make_engine();
        engine.verify_nonehash(b"seed-one");
        assert!(engine.inner.nh_dirty.load(Ordering::SeqCst));
        let fp1 = engine.inner.ns.read().unwrap().none_hash_fp().unwrap();
        engine.verify_nonehash(b"seed-two");
        let ctrl = engine.inner.control.lock().unwrap();
        assert!(ctrl.none_hash_mismatch);
        assert_ne!(
            engine.inner.block.load(Ordering::Relaxed) & BLOCK_NONE_HASH,
            0
        );
        drop(ctrl);
        assert_eq!(
            engine.inner.stats_map().get("none_hash_mismatch"),
            Some(&1.0)
        );
        // Existing fingerprint was not overwritten.
        assert_eq!(engine.inner.ns.read().unwrap().none_hash_fp().unwrap(), fp1);
        // Empty value keeps the NONE_HASH bit too.
        engine.verify_nonehash(b"");
        assert_ne!(
            engine.inner.block.load(Ordering::Relaxed) & BLOCK_NONE_HASH,
            0
        );
        // Matching again clears only the mismatch bit.
        engine.verify_nonehash(b"seed-one");
        let ctrl = engine.inner.control.lock().unwrap();
        assert!(!ctrl.none_hash_mismatch);
        assert_eq!(
            engine.inner.block.load(Ordering::Relaxed) & BLOCK_NONE_HASH,
            0
        );
    }

    #[test]
    fn epoch_recompute_clears_old_none_hash_fp_for_reconfirmation() {
        let mut ns = NsInfo::parse(
            r#"{"ns_id":"old","fields":{"weights_epoch":"fenced","model_fp":"aa","none_hash_fp":"ab"}}"#,
        )
        .unwrap();
        assert_eq!(ns.none_hash_fp().as_deref(), Some("ab"));
        let new_id = ns.recompute_for_epoch_gen(4, "gen-x");
        assert_ne!(new_id, "old");
        assert_eq!(ns.none_hash_fp(), None);
        assert_eq!(ns.fields["weights_epoch"], json!("fenced:4"));
        assert_eq!(ns.fields["kvcat_generation"], json!("gen-x"));
        assert!(engine_epoch_field_ok(&ns));
    }

    fn engine_epoch_field_ok(ns: &NsInfo) -> bool {
        ns.fields["weights_epoch"] == json!("fenced:4")
    }

    #[tokio::test]
    async fn expire_queued_cancels_and_releases_accounting() {
        let engine = make_engine();
        let inner = engine.inner.clone();
        let k = offload_key(1);
        let kid = key_id_string(&k).unwrap();
        {
            let mut p = inner.presence.write().unwrap();
            p.add_pending_write(&kid);
        }
        inner.budget.lock().unwrap().inflight_write_bytes = 8;
        let mut put = make_put_job(&inner, vec![k.clone()]);
        put.deadline = Instant::now() - Duration::from_millis(1);
        let mut get = make_get_job(&inner, vec![k]);
        get.deadline = Instant::now() - Duration::from_millis(1);
        {
            let mut q = inner.queue.lock().unwrap();
            q.puts.push_back(put);
            q.reads.push(get);
        }
        let n = expire_queued(&inner, Instant::now());
        assert_eq!(n, 2);
        assert_eq!(inner.budget.lock().unwrap().inflight_write_bytes, 0);
        assert!(!inner
            .presence
            .read()
            .unwrap()
            .maybe_present_for_write(&kid, 0));
        let comps: Vec<Completion> = engine.poll();
        assert_eq!(comps.len(), 2);
        let now_abs = mono_finished_at();
        for c in &comps {
            assert!(!c.ok.iter().any(|b| *b));
            assert!(c.failures.iter().all(|f| *f == FAIL_CANCELLED));
            // DP-01: finished_at is absolute CLOCK_MONOTONIC seconds, same
            // domain as Python time.monotonic().
            assert!(
                (c.finished_at - now_abs).abs() < 5.0,
                "finished_at={} now={}",
                c.finished_at,
                now_abs
            );
            assert_eq!(c.outcome, Outcome::QueueExpired);
            assert_eq!(c.service_seconds, 0.0);
            assert!((c.queue_seconds - c.seconds).abs() < 1e-6);
        }
    }

    #[tokio::test]
    async fn dispatcher_selects_multiple_read_jobs_and_aged_writes() {
        let engine = make_engine();
        let inner = engine.inner.clone();
        {
            let mut q = inner.queue.lock().unwrap();
            for i in 0..4u8 {
                let mut j = make_get_job(&inner, vec![offload_key(i + 1)]);
                j.remaining_bytes = 128.0 * 8.0;
                q.reads.push(j);
            }
        }
        let now = Instant::now();
        // Four read jobs can all be dispatched concurrently (no job-level cap).
        for _ in 0..4 {
            let next = {
                let mut q = inner.queue.lock().unwrap();
                select_next_job(&inner, &mut q, now, true, true, true)
            };
            assert!(matches!(next, Some(Ok(_))));
        }
        assert_eq!(inner.queue.lock().unwrap().active_reads, 4);
        // Fresh PUT yields to queued reads; aged PUT starts even with reads.
        let put = make_put_job(&inner, vec![offload_key(9)]);
        let mut read = make_get_job(&inner, vec![offload_key(10)]);
        read.remaining_bytes = 8.0;
        {
            let mut q = inner.queue.lock().unwrap();
            q.puts.push_back(put);
            q.reads.push(read);
        }
        let next = {
            let mut q = inner.queue.lock().unwrap();
            select_next_job(&inner, &mut q, Instant::now(), true, true, true)
        };
        assert!(
            matches!(next, Some(Ok(_))),
            "fresh put must not starve reads"
        );
        {
            let mut q = inner.queue.lock().unwrap();
            q.puts.front_mut().unwrap().submitted = Instant::now() - Duration::from_secs(2);
            let aged = select_next_job(&inner, &mut q, Instant::now(), true, true, true);
            assert!(matches!(aged, Some(Err(_))), "aged put should start");
        }
        // Fresh read is still selected when write_gate is false.
        {
            let mut q = inner.queue.lock().unwrap();
            let mut read2 = make_get_job(&inner, vec![offload_key(11)]);
            read2.remaining_bytes = 8.0;
            q.reads.push(read2);
            let next = select_next_job(&inner, &mut q, Instant::now(), true, true, false);
            assert!(matches!(next, Some(Ok(_))));
        }
    }

    #[tokio::test]
    async fn fail_queued_puts_skips_and_releases_budget() {
        let engine = make_engine();
        let inner = engine.inner.clone();
        let k = offload_key(1);
        let kid = key_id_string(&k).unwrap();
        {
            let mut p = inner.presence.write().unwrap();
            p.add_pending_write(&kid);
        }
        inner.budget.lock().unwrap().inflight_write_bytes = 8;
        {
            let mut q = inner.queue.lock().unwrap();
            q.puts.push_back(make_put_job(&inner, vec![k]));
        }
        assert_eq!(fail_queued_puts(&inner, FAIL_SKIPPED), 1);
        assert_eq!(inner.budget.lock().unwrap().inflight_write_bytes, 0);
        assert!(!inner
            .presence
            .read()
            .unwrap()
            .maybe_present_for_write(&kid, 0));
        let comps = engine.poll();
        assert_eq!(comps.len(), 1);
        assert!(comps[0].failures.iter().all(|f| *f == FAIL_SKIPPED));
        // Write gate is false until the engine is ready.
        assert!(!inner.write_gate_ready());
    }

    #[tokio::test]
    async fn run_get_job_stops_on_breaker_open_and_first_failure() {
        let mut cfg = base_cfg();
        cfg["io"]["max_inflight_reads"] = json!(1);
        let engine = make_engine_v(cfg.clone());
        let inner = engine.inner.clone();
        inner
            .breaker
            .lock()
            .unwrap()
            .open(mono_now_ms() as f64 / 1000.0);
        let job = make_get_job(&inner, vec![offload_key(1), offload_key(2), offload_key(3)]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert!(comp.failures.iter().all(|f| *f == FAIL_CANCELLED));
        assert_eq!(inner.budget.lock().unwrap().inflight_read_bytes, 0);

        let engine2 = make_engine_v(cfg);
        let inner2 = engine2.inner.clone();
        let job2 = make_get_job(
            &inner2,
            vec![offload_key(1), offload_key(2), offload_key(3)],
        );
        let comp2 = get::run_get_job(inner2.clone(), job2).await;
        // No slot region: first item fails locally, remaining items are never issued.
        assert_eq!(comp2.failures[0], FAIL_LOCAL);
        assert!(comp2.failures[1..].iter().all(|f| *f == FAIL_CANCELLED));
        assert_eq!(comp2.bytes, 0);
    }

    #[tokio::test]
    async fn run_put_job_write_not_ready_skips_and_cancel_not_breaker_sample() {
        let engine = make_engine();
        let inner = engine.inner.clone();
        let job = make_put_job(&inner, vec![offload_key(1)]);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_SKIPPED]);
        let now_s = mono_now_ms() as f64 / 1000.0;
        assert_eq!(
            inner.write_breaker.lock().unwrap().window_counts(now_s).1,
            0
        );

        let engine2 = make_engine();
        let inner2 = engine2.inner.clone();
        inner2.ready.store(true, Ordering::SeqCst);
        inner2.closed.store(true, Ordering::SeqCst);
        let job2 = make_put_job(&inner2, vec![offload_key(1)]);
        let comp2 = put::run_put_job(inner2.clone(), job2).await;
        assert_eq!(comp2.failures, vec![FAIL_CANCELLED]);
        let now_s = mono_now_ms() as f64 / 1000.0;
        // DP-02: cancellation is not a write-breaker sample.
        assert_eq!(
            inner2.write_breaker.lock().unwrap().window_counts(now_s).1,
            0
        );
        assert!(inner2.metrics.write_rows_cancelled.load(Ordering::Relaxed) >= 1);
    }

    #[tokio::test]
    async fn run_put_job_claim_busy_tombstoned_skips_and_granted_releases() {
        let (url, _seen) = spawn_http_server(|req| {
            if req.path.contains("/claim") {
                (
                    200,
                    br#"{"results":["busy","tombstoned","granted"]}"#.to_vec(),
                )
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let engine = make_engine();
        let inner = engine.inner.clone();
        inner.ready.store(true, Ordering::SeqCst);
        inner.control.lock().unwrap().kvcat = Some(Arc::new(KvcatClient::new(&url, None)));
        let keys = vec![offload_key(1), offload_key(2), offload_key(3)];
        let job = make_put_job(&inner, keys);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures[0], FAIL_SKIPPED);
        assert_eq!(comp.failures[1], FAIL_SKIPPED);
        // Granted key had no slot region -> FAIL_LOCAL and must be queued for release.
        assert_eq!(comp.failures[2], FAIL_LOCAL);
        let now_s = mono_now_ms() as f64 / 1000.0;
        assert_eq!(
            inner.write_breaker.lock().unwrap().window_counts(now_s).1,
            0
        );
        let pending = inner.control.lock().unwrap().pending_releases.len();
        assert_eq!(pending, 1);
    }

    #[tokio::test]
    async fn run_put_job_claim_unavailable_skipped_with_best_effort_release() {
        let engine = make_engine();
        let inner = engine.inner.clone();
        inner.ready.store(true, Ordering::SeqCst);
        inner.control.lock().unwrap().kvcat =
            Some(Arc::new(KvcatClient::new("http://127.0.0.1:1", None)));
        let keys = vec![offload_key(1), offload_key(2)];
        let job = make_put_job(&inner, keys);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert!(comp.failures.iter().all(|f| *f == FAIL_SKIPPED));
        assert_eq!(inner.control.lock().unwrap().pending_releases.len(), 2);
    }

    #[tokio::test]
    async fn run_put_job_success_completes_before_async_publish() {
        let (kv_url, _kvseen) = spawn_http_server(|req| {
            if req.path.contains("/claim") {
                (200, br#"{"results":["granted"]}"#.to_vec())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let (s3_url, s3seen) = spawn_http_server(|req| {
            if req.method == "PUT" {
                (200, Vec::new())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let engine = make_engine();
        let inner = engine.inner.clone();
        inner.ready.store(true, Ordering::SeqCst);
        {
            let mut c = inner.control.lock().unwrap();
            c.kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
            c.s3 = Some(Arc::new(S3Store::new(
                vec![s3_url],
                "kv-test-bucket",
                "us-east-1",
                s3_creds(),
            )));
        }
        let mut buf = vec![0u8; 8];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        let job = make_put_job(&inner, vec![offload_key(1)]);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(comp.bytes, 8);
        // The job returns its completion to the dispatcher (the sole pusher,
        // preventing duplicate completions) while publish is deferred and
        // queued for the background publish loop.
        assert!(engine.poll().is_empty());
        assert_eq!(inner.control.lock().unwrap().pending_publishes.len(), 1);
        assert!(s3seen.lock().unwrap().iter().any(|r| r.method == "PUT"));
    }

    #[tokio::test]
    async fn s3_startup_probe_warn_vs_fail_and_config_error() {
        let (url, _seen) =
            spawn_http_server(|_req| (403, b"<Error><Code>AccessDenied</Code></Error>".to_vec()))
                .await;
        let mut cfg = base_cfg();
        cfg["startup_probe"] = json!("warn");
        let engine = make_engine_v(cfg);
        let inner = engine.inner.clone();
        let s3 = Arc::new(S3Store::new(
            vec![url.clone()],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        ));
        assert!(run_startup_probe(&inner, &s3).await.is_ok());
        assert!(inner.metrics.config_error_count() >= 1);

        let (url2, _seen2) =
            spawn_http_server(|_req| (403, b"<Error><Code>AccessDenied</Code></Error>".to_vec()))
                .await;
        let mut cfg2 = base_cfg();
        cfg2["startup_probe"] = json!("fail");
        let engine2 = make_engine_v(cfg2);
        let inner2 = engine2.inner.clone();
        let s3b = Arc::new(S3Store::new(
            vec![url2],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        ));
        assert!(run_startup_probe(&inner2, &s3b).await.is_err());
    }

    #[test]
    fn mac_key_file_validation_and_stats_gauge() {
        let base = std::path::PathBuf::from("/tmp/opencode");
        let _ = std::fs::create_dir_all(&base);
        let path = base.join(format!("kvs3-mac-{}.key", std::process::id()));
        std::fs::write(
            &path,
            "secret-mac
",
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let mut cfg = base_cfg();
        cfg["mac_key_file"] = json!(path.to_string_lossy());
        let engine = make_engine_v(cfg.clone());
        assert_eq!(engine.inner.stats_map().get("mac_enabled"), Some(&1.0));
        assert_eq!(
            engine.inner.control.lock().unwrap().mac_key.as_deref(),
            Some(b"secret-mac".as_slice())
        );
        assert_eq!(
            engine.inner.control.lock().unwrap().mac_key_derived,
            Some(kvs3_common::xxh3::kv_mac_key_from_secret(b"secret-mac"))
        );
        // Invalid permissions rejected (no silent fallback).
        let parsed = EngineConfig::parse(&cfg.to_string(), 8).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load_mac_key(&parsed).is_err());
        // Empty file rejected.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(&path, "   ").unwrap();
        assert!(load_mac_key(&parsed).is_err());
        // Missing file rejected.
        let _ = std::fs::remove_file(&path);
        assert!(load_mac_key(&parsed).is_err());
        // Non-file rejected.
        let dir = base.join(format!("kvs3-macdir-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let mut cfg_dir = cfg.clone();
        cfg_dir["mac_key_file"] = json!(dir.to_string_lossy());
        let parsed_dir = EngineConfig::parse(&cfg_dir.to_string(), 8).unwrap();
        assert!(load_mac_key(&parsed_dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn credentials_file_reloads_from_disk() {
        let base = std::path::PathBuf::from("/tmp/opencode");
        let _ = std::fs::create_dir_all(&base);
        let path = base.join(format!("kvs3-creds-{}.json", std::process::id()));
        std::fs::write(
            &path,
            r#"{"access_key_id":"ak1","secret_access_key":"sk1","session_token":null}"#,
        )
        .unwrap();
        let mut c = base_cfg();
        c["credentials_file"] = json!(path.to_string_lossy());
        let engine = make_engine_v(c);
        let inner = engine.inner.clone();
        let creds1 = load_credentials(&inner.cfg).unwrap();
        assert_eq!(creds1.access_key_id, "ak1");
        std::fs::write(
            &path,
            r#"{"access_key_id":"ak2","secret_access_key":"sk2","session_token":"tok"}"#,
        )
        .unwrap();
        let creds2 = load_credentials(&inner.cfg).unwrap();
        assert_eq!(creds2.access_key_id, "ak2");
        assert_eq!(creds2.session_token.as_deref(), Some("tok"));
        let s3 = refresh_s3_credentials(&inner).unwrap();
        assert!(Arc::ptr_eq(
            &s3,
            inner.control.lock().unwrap().s3.as_ref().unwrap()
        ));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn apply_decoded_snapshot_builds_fuse16_filter() {
        let engine = make_engine();
        let inner = engine.inner.clone();
        let k = offload_key(7);
        let kid = key_id_string(&k).unwrap();
        let filter = Fuse16::build(&[kid.as_bytes().to_vec()]).unwrap();
        let snap = Snapshot {
            ns: inner.current_ns_id(),
            seq: 42,
            keys: 1,
            filter: Some(filter.to_snapshot()),
            built_at_ms: 0,
        };
        let bin = encode_snapshot_binary(&snap).unwrap();
        let decoded = kvs3_common::snapfmt::decode_snapshot_bytes(&bin).unwrap();
        inner.apply_decoded_snapshot(decoded).unwrap();
        assert_eq!(inner.control.lock().unwrap().seq, 42);
        assert!(engine.maybe_present(&k));
        // Legacy JSON snapshot path still works too.
        let snap2 = Snapshot {
            ns: inner.current_ns_id(),
            seq: 43,
            keys: 0,
            filter: None,
            built_at_ms: 0,
        };
        inner.apply_snapshot(&snap2);
        assert_eq!(inner.control.lock().unwrap().seq, 43);
        assert!(!engine.maybe_present(&k));
    }

    #[tokio::test]
    async fn fetch_snapshot_prefers_kvcat_then_new_s3_partition() {
        let ns_id = "ns-placeholder";
        let k = offload_key(3);
        let kid = key_id_string(&k).unwrap();
        let filter = Fuse16::build(&[kid.as_bytes().to_vec()]).unwrap();
        let snap = Snapshot {
            ns: ns_id.into(),
            seq: 9,
            keys: 1,
            filter: Some(filter.to_snapshot()),
            built_at_ms: 0,
        };
        let bin = encode_snapshot_binary(&snap).unwrap();
        let (kv_url, _kvseen) = spawn_http_server(|_| (404, b"{\"error\":\"no\"}".to_vec())).await;
        let new_partition = format!("kvcat-meta/kv-test-bucket/{ns_id}/snap-latest");
        let bin2 = bin.clone();
        let partition2 = new_partition.clone();
        let (s3_url, s3seen) = spawn_http_server(move |req| {
            if req.path.contains(&partition2) {
                (200, bin2.clone())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let engine = make_engine();
        let inner = engine.inner.clone();
        let kvcat = Arc::new(KvcatClient::new(&kv_url, None));
        let s3 = Arc::new(S3Store::new(
            vec![s3_url],
            &inner.cfg.catalog_meta_bucket,
            "us-east-1",
            s3_creds(),
        ));
        let decoded = fetch_snapshot(&inner, &kvcat, &s3, ns_id, true)
            .await
            .unwrap();
        assert_eq!(decoded.seq, 9);
        inner.apply_decoded_snapshot(decoded).unwrap();
        assert!(engine.maybe_present(&k));
        let seen = s3seen.lock().unwrap();
        assert!(!seen.is_empty());
        // New bucket-partitioned key is attempted first.
        assert!(seen[0].path.contains(&new_partition));
    }

    #[tokio::test]
    async fn initial_init_fenced_and_drain_fence_preservation() {
        // Fenced init: fetches epoch+generation, recomputes ns, clears fenced.
        let (kv_url, seen) = spawn_http_server(|req| {
            if req.path.starts_with("/v1/epoch") {
                return (200, br#"{"epoch":3,"generation":"gen3"}"#.to_vec());
            }
            if req.path.ends_with("/snapshot") {
                let ns = ns_from_path(&req.path, "snapshot");
                let body =
                    format!(r#"{{"ns":"{ns}","seq":7,"keys":0,"filter":null,"built_at_ms":0}}"#);
                return (200, body.into_bytes());
            }
            if req.path.ends_with("/register") {
                return (200, br#"{"status":"ok"}"#.to_vec());
            }
            (404, b"{}".to_vec())
        })
        .await;
        let (s3_url, _s3seen) =
            spawn_http_server(|_| (200, b"<ListBucketResult></ListBucketResult>".to_vec())).await;
        let mut cfg = base_cfg();
        cfg["catalog_url"] = json!(kv_url);
        cfg["endpoints"] = json!([s3_url.clone()]);
        cfg["namespace"]["weights_epoch"] = json!("fenced");
        let engine = make_engine_v(cfg.clone());
        let inner = engine.inner.clone();
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![s3_url],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        initial_init(&inner).await.unwrap();
        assert!(inner.ready.load(Ordering::SeqCst));
        {
            let c = inner.control.lock().unwrap();
            assert_eq!(c.local_epoch, 3);
            assert_eq!(c.local_generation, "gen3");
            assert!(!c.fenced);
            assert!(c.drained_for.is_none());
        }
        let expected_id = {
            let mut ns = NsInfo::parse(
                r#"{"ns_id":"ns-placeholder","fields":{"weights_epoch":"fenced","model_fp":"aa","hash_algo":"sha256_cbor"}}"#,
            )
            .unwrap();
            ns.recompute_for_epoch_gen(3, "gen3")
        };
        assert_eq!(inner.current_ns_id(), expected_id);
        {
            let seen = seen.lock().unwrap();
            assert!(seen.iter().any(|r| r.path.ends_with("/register")
                && String::from_utf8_lossy(&r.body).contains("\"bucket\"")));
        }

        // Drain raised during init must be preserved (R2-05).
        let (kv_url2, _seen2) = spawn_http_server(|req| {
            if req.path.ends_with("/snapshot") {
                let ns = ns_from_path(&req.path, "snapshot");
                let body =
                    format!(r#"{{"ns":"{ns}","seq":1,"keys":0,"filter":null,"built_at_ms":0}}"#);
                return (200, body.into_bytes());
            }
            if req.path.ends_with("/register") {
                return (200, br#"{"status":"ok"}"#.to_vec());
            }
            (404, b"{}".to_vec())
        })
        .await;
        let (s3_url2, _s3seen2) =
            spawn_http_server(|_| (200, b"<ListBucketResult></ListBucketResult>".to_vec())).await;
        let mut cfg2 = base_cfg();
        cfg2["catalog_url"] = json!(kv_url2);
        cfg2["endpoints"] = json!([s3_url2.clone()]);
        let engine2 = make_engine_v(cfg2);
        let inner2 = engine2.inner.clone();
        inner2.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![s3_url2],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        {
            let mut c = inner2.control.lock().unwrap();
            c.drain_counter = 1;
            c.drained_for = Some((0, String::new()));
        }
        initial_init(&inner2).await.unwrap();
        assert!(inner2.ready.load(Ordering::SeqCst));
        assert!(inner2.control.lock().unwrap().fenced);
    }

    #[tokio::test]
    async fn attempt_switch_two_phase_failure_keeps_old_ns_then_retries() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls2 = calls.clone();
        let (kv_url, _seen) = spawn_http_server(move |req| {
            if req.path.ends_with("/register") {
                let n = calls2.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    return (500, b"{}".to_vec());
                }
                return (200, br#"{"status":"ok"}"#.to_vec());
            }
            if req.path.ends_with("/snapshot") {
                let ns = ns_from_path(&req.path, "snapshot");
                let body =
                    format!(r#"{{"ns":"{ns}","seq":9,"keys":0,"filter":null,"built_at_ms":0}}"#);
                return (200, body.into_bytes());
            }
            (404, b"{}".to_vec())
        })
        .await;
        let mut cfg = base_cfg();
        cfg["namespace"]["weights_epoch"] = json!("fenced");
        let engine = make_engine_v(cfg);
        let inner = engine.inner.clone();
        {
            let mut ns = inner.ns.write().unwrap();
            ns.recompute_for_epoch_gen(1, "g1");
        }
        {
            let mut c = inner.control.lock().unwrap();
            c.local_epoch = 1;
            c.local_generation = "g1".into();
            c.observed_epoch = 1;
            c.observed_generation = "g1".into();
            c.fenced = true;
            c.drained_for = Some((2, "g2".into()));
            c.kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
            c.s3 = Some(Arc::new(S3Store::new(
                vec!["http://127.0.0.1:1".into()],
                "kv-test-bucket",
                "us-east-1",
                s3_creds(),
            )));
        }
        let old_ns = inner.current_ns_id();
        inner.control.lock().unwrap().none_hash_mismatch = true;
        inner.set_block_bit(BLOCK_NONE_HASH, true);
        // First attempt fails at register: old ns/local epoch unchanged.
        assert!(attempt_switch(&inner, 2, "g2").await.is_err());
        assert_eq!(inner.current_ns_id(), old_ns);
        {
            let c = inner.control.lock().unwrap();
            assert_eq!(c.local_epoch, 1);
            assert_eq!(c.local_generation, "g1");
            assert!(c.fenced);
        }
        // Next attempt retries and commits atomically.
        let keep = attempt_switch(&inner, 2, "g2").await.unwrap();
        assert!(!keep);
        {
            let c = inner.control.lock().unwrap();
            assert_eq!(c.local_epoch, 2);
            assert_eq!(c.local_generation, "g2");
            assert!(!c.fenced);
            assert!(c.drained_for.is_none());
            assert_eq!(c.seq, 9);
            assert!(!c.none_hash_mismatch);
        }
        assert_eq!(inner.block.load(Ordering::SeqCst) & BLOCK_NONE_HASH, 0);
        let expected_id = {
            let mut ns = NsInfo::parse(
                r#"{"ns_id":"ns-placeholder","fields":{"weights_epoch":"fenced","model_fp":"aa","hash_algo":"sha256_cbor"}}"#,
            )
            .unwrap();
            ns.recompute_for_epoch_gen(2, "g2")
        };
        assert_eq!(inner.current_ns_id(), expected_id);
        // Previous ns is gone; new ns allows re-confirming none_hash.
        engine.verify_nonehash(b"new-seed");
        assert_eq!(
            engine.inner.block.load(Ordering::Relaxed) & BLOCK_NONE_HASH,
            0
        );
    }

    #[test]
    fn current_ns_id_returns_actual_namespace_while_fenced() {
        let mut cfg = base_cfg();
        cfg["namespace"]["weights_epoch"] = json!("fenced");
        let engine = make_engine_v(cfg);
        let inner = engine.inner.clone();
        inner.control.lock().unwrap().fenced = true;
        let expected = {
            let mut ns = inner.ns.write().unwrap();
            ns.recompute_for_epoch(7)
        };
        assert_eq!(inner.current_ns_id(), expected);
        assert_ne!(inner.current_ns_id(), "ns-placeholder");
    }

    #[tokio::test]
    async fn st1_bounds_keep_control_maps_bounded() {
        let engine = make_engine();
        let inner = engine.inner.clone();
        // DP-02: frontier table is two-gen bounded (GEN_CAP each) and the
        // report outbox is bounded to 4096 entries with dropped accounting.
        for i in 0..(frontier::FRONTIER_OUTBOX_CAP + 10) {
            let mut key = offload_key((i % 199) as u8);
            key[..4].copy_from_slice(&(i as u32).to_le_bytes());
            inner.note_frontier_raw(&key, "req");
        }
        assert_eq!(inner.metrics.frontier_dropped.load(Ordering::Relaxed), 10);
        assert_eq!(inner.frontier.len(), frontier::FRONTIER_OUTBOX_CAP + 10);
        // pending_publishes bounded to 4096 with dropped counter.
        let objs: Vec<ObjMeta> = (0..(PENDING_PUBLISHES_CAP + 5))
            .map(|i| ObjMeta {
                key: format!("k{i}"),
                len: 8,
                pos: 0,
                parent: "-".into(),
                class: "auto".into(),
                xxh3: "00".into(),
                durability: String::new(),
                seg: String::new(),
                seg_off: 0,
                mac: String::new(),
            })
            .collect();
        inner.enqueue_publishes("ns-x", objs);
        assert_eq!(
            inner.control.lock().unwrap().pending_publishes.len(),
            PENDING_PUBLISHES_CAP
        );
        assert_eq!(inner.metrics.dropped_publishes.load(Ordering::Relaxed), 5);
        assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 40);
        // report_buf bounded; access has a larger per-second cap and overflow
        // is accounted rather than silently dropped.
        for i in 0..(REPORT_ACCESS_CAP + 10) {
            let k = offload_key((i % 199) as u8);
            inner.queue_access_raw(&k);
        }
        for i in 0..(REPORT_BUF_CAP + 10) {
            inner.queue_absent(&format!("k{i}"), "404");
            inner.queue_corrupt(&format!("k{i}"), "len");
        }
        assert_eq!(
            inner.metrics.report_access_dropped.load(Ordering::Relaxed),
            10
        );
        let c = inner.control.lock().unwrap();
        assert_eq!(c.report_buf.access.len(), REPORT_ACCESS_CAP);
        assert_eq!(c.report_buf.absent.len(), REPORT_BUF_CAP);
        assert_eq!(c.report_buf.corrupt.len(), REPORT_BUF_CAP);
        drop(c);
        assert!(inner.stats_map().contains_key("report_access_dropped"));
    }

    #[test]
    fn queue_access_raw_roundtrips_and_counts_short_key_drop() {
        let engine = make_engine();
        let inner = engine.inner.clone();
        let k = offload_key(42);
        let kid = key_id_string(&k).unwrap();
        inner.queue_access_raw(&k);
        {
            let c = inner.control.lock().unwrap();
            assert_eq!(c.report_buf.access.len(), 1);
            assert_eq!(access_report_kids(&c.report_buf.access), vec![kid.clone()]);
        }
        assert_eq!(
            inner.metrics.report_access_dropped.load(Ordering::Relaxed),
            0
        );
        // Keys shorter than 4 bytes cannot be represented; accounted as dropped.
        inner.queue_access_raw(&[1, 2, 3]);
        assert_eq!(
            inner.metrics.report_access_dropped.load(Ordering::Relaxed),
            1
        );
        assert_eq!(inner.control.lock().unwrap().report_buf.access.len(), 1);
        assert_eq!(
            inner.stats_map().get("report_buf_access_len").copied(),
            Some(1.0)
        );
    }

    #[test]
    fn report_failure_requeue_access_keys_respects_cap_and_counts_dropped() {
        let pk = PresKey::from_raw_bytes(&offload_key(5)).unwrap();
        let mut buf = ReportBuffer {
            access: vec![pk.clone(); REPORT_ACCESS_CAP - 2],
            ..Default::default()
        };
        let dropped = requeue_access_keys(&mut buf, vec![pk.clone(); 5]);
        assert_eq!(dropped, 3);
        assert_eq!(buf.access.len(), REPORT_ACCESS_CAP);
        // Non-full requeue preserves order and converts back to kid strings.
        let mut buf2 = ReportBuffer::default();
        let keys: Vec<PresKey> = (1..=3u8)
            .map(|i| PresKey::from_raw_bytes(&offload_key(i)).unwrap())
            .collect();
        let expected = access_report_kids(&keys);
        assert_eq!(requeue_access_keys(&mut buf2, keys), 0);
        assert_eq!(buf2.access.len(), 3);
        assert_eq!(access_report_kids(&buf2.access), expected);
    }
    #[test]
    fn lookup_probe_flags_and_zero_alloc_cooldown_check() {
        let engine = make_engine();
        let inner = engine.inner.clone();
        let k = offload_key(9);
        let kid = key_id_string(&k).unwrap();
        assert_eq!(engine.lookup_probe(&k), 0);
        assert_eq!(engine.lookup_probe(&[1, 2, 3]), 0);
        inner.presence.write().unwrap().apply_add(&kid, 1);
        assert_eq!(engine.lookup_probe(&k) & 1, 1);
        inner.presence.write().unwrap().mark_cooldown(
            &kid,
            mono_now_ms(),
            KEY_COOLDOWN_DEFAULT_MS,
            "parent",
        );
        assert_eq!(engine.lookup_probe(&k) & 4, 4);
        inner
            .presence
            .write()
            .unwrap()
            .mark_absent(&kid, 0, mono_now_ms());
        let flags = engine.lookup_probe(&k);
        // is_absent overrides maybe_present, while cooldown is orthogonal.
        assert_eq!(flags & 1, 0);
        assert_ne!(flags & 2, 0);
        assert_ne!(flags & 4, 0);
        assert!(inner.presence.read().unwrap().has_cooldown(&kid));
        inner.presence.write().unwrap().clear_cooldown(&kid);
        assert!(!inner.presence.read().unwrap().has_cooldown(&kid));
        assert_eq!(engine.lookup_probe(&k) & 4, 0);
    }

    #[test]
    fn lookup_probe_tentative_flag_and_delta_apply() {
        let engine = make_engine();
        let inner = engine.inner.clone();
        let k = offload_key(13);
        let kid = key_id_string(&k).unwrap();
        assert_eq!(engine.lookup_probe(&k) & 8, 0);
        let now = mono_now_ms();
        inner
            .presence
            .write()
            .unwrap()
            .set_tentative_kids([(kid.as_str(), 5000)], now);
        let flags = engine.lookup_probe(&k);
        assert_ne!(flags & 8, 0);
        assert_eq!(flags & 1, 0);
        assert_eq!(inner.stats_map().get("presence_tentative_len"), Some(&1.0));
        // Published/add key takes priority over stale tentative.
        inner.presence.write().unwrap().apply_add(&kid, 1);
        let flags = engine.lookup_probe(&k);
        assert_eq!(flags & 8, 0);
        assert_eq!(flags & 1, 1);

        // Delta apply: adds/removes plus tentative replacement; an old kvcat
        // delta without tentative clears prior hints.
        let mut p = Presence::new();
        let k2 = offload_key(14);
        let kid2 = key_id_string(&k2).unwrap();
        let meta = ObjMeta {
            key: kid.clone(),
            len: 1,
            pos: 0,
            parent: "-".into(),
            class: "auto".into(),
            xxh3: String::new(),
            durability: String::new(),
            seg: String::new(),
            seg_off: 0,
            mac: String::new(),
        };
        let d = Delta {
            seq: 2,
            adds: vec![meta],
            removes: vec!["gone".into()],
            tentative: vec![TentativeKey {
                key: kid2.clone(),
                ttl_ms: 5000,
            }],
        };
        apply_delta_to_presence(&mut p, &d, 100);
        assert!(p.maybe_present(&kid, 100));
        assert!(!p.maybe_present("gone", 100));
        assert!(p.is_tentative(&kid2, 100));
        assert_eq!(p.tentative_count(), 1);
        let old = Delta {
            seq: 3,
            adds: vec![],
            removes: vec![],
            tentative: vec![],
        };
        apply_delta_to_presence(&mut p, &old, 200);
        assert_eq!(p.tentative_count(), 0);
    }

    #[tokio::test]
    async fn get_success_clears_cooldown_and_cooldown_fast_fails() {
        let body = vec![7u8; 8];
        let xxh_hex = kvs3_common::xxh3::xxh3_hex(&body);
        let engine = make_engine();
        let inner = engine.inner.clone();
        let k = offload_key(11);
        let kid = key_id_string(&k).unwrap();
        let ns_id = inner.current_ns_id();
        let inner_srv = inner.clone();
        let kid_srv = kid.clone();
        let ns_srv = ns_id.clone();
        let body_srv = body.clone();
        let req_count = Arc::new(AtomicUsize::new(0));
        let req_count2 = req_count.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else {
                    break;
                };
                let inner_srv = inner_srv.clone();
                let kid_srv = kid_srv.clone();
                let ns_srv = ns_srv.clone();
                let body_srv = body_srv.clone();
                let xxh_hex = xxh_hex.clone();
                let req_count = req_count2.clone();
                tokio::spawn(async move {
                    let bytes = read_http_request(&mut s).await;
                    let text = String::from_utf8_lossy(&bytes);
                    if !text.starts_with("GET ") {
                        return;
                    }
                    req_count.fetch_add(1, Ordering::SeqCst);
                    // Inject a cooldown while the request is in flight so the
                    // success path must observe it under a read lock and clear it.
                    inner_srv.presence.write().unwrap().mark_cooldown(
                        &kid_srv,
                        mono_now_ms(),
                        KEY_COOLDOWN_DEFAULT_MS,
                        "parent",
                    );
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nx-amz-meta-kv-ns: {}\r\nx-amz-meta-kv-key: {}\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {}\r\nConnection: close\r\n\r\n",
                        body_srv.len(),
                        ns_srv,
                        kid_srv,
                        xxh_hex
                    );
                    let _ = s.write_all(head.as_bytes()).await;
                    let _ = s.write_all(&body_srv).await;
                });
            }
        });
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![format!("http://{addr}")],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        inner.ready.store(true, Ordering::SeqCst);
        let mut buf = vec![0u8; 32];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 4, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        let job = make_get_job(&inner, vec![k.clone()]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(comp.bytes, 8);
        assert_eq!(inner.presence.read().unwrap().cooldown_count(), 0);
        assert_eq!(inner.metrics.zero_copy_objects.load(Ordering::Relaxed), 1);
        // Success path settles inflight bytes and records window bytes once.
        {
            let b = inner.budget.lock().unwrap();
            assert_eq!(b.inflight_read_bytes, 0);
            assert_eq!(b.window_bytes(), 8.0);
        }
        // Access report stores the compact raw key and converts to kid at 1 Hz.
        {
            let c = inner.control.lock().unwrap();
            assert_eq!(c.report_buf.access.len(), 1);
            assert_eq!(access_report_kids(&c.report_buf.access), vec![kid.clone()]);
        }

        // A pre-existing cooldown fast-fails without any S3 request.
        inner.presence.write().unwrap().mark_cooldown(
            &kid,
            mono_now_ms(),
            KEY_COOLDOWN_DEFAULT_MS,
            "parent",
        );
        let job2 = make_get_job(&inner, vec![k]);
        let comp2 = get::run_get_job(inner.clone(), job2).await;
        assert_eq!(comp2.failures, vec![FAIL_LOCAL]);
        assert!(inner.presence.read().unwrap().has_cooldown(&kid));
        assert_eq!(req_count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn get_budget_waiters_wake_without_lost_wakeups() {
        let mut cfg = base_cfg();
        cfg["io"]["max_inflight_reads"] = json!(12);
        // Small link rate makes q_max = max(b_share, row_bytes * K_WAY) = 64,
        // so only 8 of the 12 concurrent 8-byte reads fit the budget.
        cfg["io"]["link_bytes_per_s"] = json!(10);
        let engine = make_engine_v(cfg);
        let inner = engine.inner.clone();
        inner.ready.store(true, Ordering::SeqCst);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let _ = read_http_request(&mut s).await;
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    let body = b"<Error><Code>NoSuchKey</Code></Error>";
                    let head = format!(
                        "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = s.write_all(head.as_bytes()).await;
                    let _ = s.write_all(body).await;
                });
            }
        });
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![format!("http://{addr}")],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        let mut buf = vec![0u8; 12 * 8];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 12, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        let keys: Vec<Vec<u8>> = (0..12).map(|i| offload_key((i + 1) as u8)).collect();
        let mut job = make_get_job(&inner, keys);
        job.deadline = Instant::now() + Duration::from_secs(3);
        let comp =
            tokio::time::timeout(Duration::from_secs(4), get::run_get_job(inner.clone(), job))
                .await
                .expect("budget waiters deadlocked");
        assert!(comp.failures.iter().all(|f| *f == FAIL_NOT_FOUND));
        {
            let b = inner.budget.lock().unwrap();
            assert_eq!(b.inflight_read_bytes, 0);
            assert_eq!(b.window_bytes(), 0.0);
        }
        assert_eq!(comp.bytes, 0);
        assert!(inner.control.lock().unwrap().report_buf.access.is_empty());
    }

    #[tokio::test]
    async fn run_put_job_multi_key_uploads_concurrently_in_order() {
        let (kv_url, _kvseen) = spawn_http_server(|req| {
            if req.path.contains("/claim") {
                (
                    200,
                    br#"{"results":["granted","granted","granted"]}"#.to_vec(),
                )
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cur = Arc::new(AtomicUsize::new(0));
        let maxc = Arc::new(AtomicUsize::new(0));
        let cur2 = cur.clone();
        let maxc2 = maxc.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else {
                    break;
                };
                let cur = cur2.clone();
                let maxc = maxc2.clone();
                tokio::spawn(async move {
                    let bytes = read_http_request(&mut s).await;
                    let text = String::from_utf8_lossy(&bytes);
                    if text.starts_with("PUT ") {
                        let c = cur.fetch_add(1, Ordering::SeqCst) + 1;
                        maxc.fetch_max(c, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(150)).await;
                        cur.fetch_sub(1, Ordering::SeqCst);
                        let _ = s
                            .write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            )
                            .await;
                    } else {
                        let _ = s
                            .write_all(
                                b"HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                            )
                            .await;
                    }
                });
            }
        });
        let engine = make_engine();
        let inner = engine.inner.clone();
        inner.ready.store(true, Ordering::SeqCst);
        {
            let mut c = inner.control.lock().unwrap();
            c.kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
            c.s3 = Some(Arc::new(S3Store::new(
                vec![format!("http://{addr}")],
                "kv-test-bucket",
                "us-east-1",
                s3_creds(),
            )));
        }
        let keys = vec![offload_key(1), offload_key(2), offload_key(3)];
        let kids: Vec<String> = keys.iter().map(|k| key_id_string(k).unwrap()).collect();
        let mut buf = vec![0u8; 3 * 8];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 3, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        let job = make_put_job(&inner, keys);
        let t0 = Instant::now();
        let comp =
            tokio::time::timeout(Duration::from_secs(3), put::run_put_job(inner.clone(), job))
                .await
                .unwrap();
        let elapsed = t0.elapsed();
        assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK, FAIL_OK]);
        assert!(comp.ok.iter().all(|b| *b));
        assert_eq!(comp.bytes, 24);
        assert_eq!(comp.release_token, 0);
        // 3 keys with window 2 and 150ms server delay overlap; sequential would
        // take 450ms and max concurrency would be 1.
        assert!(
            maxc.load(Ordering::SeqCst) >= 2,
            "expected concurrent PUTs, max={}",
            maxc.load(Ordering::SeqCst)
        );
        assert!(elapsed < Duration::from_millis(420), "{elapsed:?}");
        let ctrl = inner.control.lock().unwrap();
        let published_keys: Vec<String> = ctrl
            .pending_publishes
            .iter()
            .map(|(_, o)| o.key.clone())
            .collect();
        assert_eq!(published_keys, kids);
        assert!(ctrl.pending_releases.is_empty());
        drop(ctrl);
        assert_eq!(inner.presence.read().unwrap().own_write_count(), 3);
        // CompletionData is returned to the dispatcher (sole pusher), not queued.
        assert!(engine.poll().is_empty());
    }

    #[tokio::test]
    async fn run_put_job_partial_failure_cancel_publishes_and_releases() {
        let (kv_url, _kvseen) = spawn_http_server(|req| {
            if req.path.contains("/claim") {
                (
                    200,
                    br#"{"results":["granted","granted","granted"]}"#.to_vec(),
                )
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let keys = vec![offload_key(1), offload_key(2), offload_key(3)];
        let kids: Vec<String> = keys.iter().map(|k| key_id_string(k).unwrap()).collect();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let kids_srv = kids.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else {
                    break;
                };
                let kids = kids_srv.clone();
                tokio::spawn(async move {
                    let bytes = read_http_request(&mut s).await;
                    let text = String::from_utf8_lossy(&bytes);
                    let first = text.lines().next().unwrap_or("");
                    let path = first.split(' ').nth(1).unwrap_or("");
                    if path.contains(&kids[0]) {
                        let _ = s
                            .write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            )
                            .await;
                    } else if path.contains(&kids[1]) {
                        let _ = s
                            .write_all(
                                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                            )
                            .await;
                    } else {
                        // Exceed the job deadline so this key is cancelled.
                        tokio::time::sleep(Duration::from_millis(600)).await;
                        let _ = s
                            .write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            )
                            .await;
                    }
                });
            }
        });
        let engine = make_engine();
        let inner = engine.inner.clone();
        inner.ready.store(true, Ordering::SeqCst);
        {
            let mut c = inner.control.lock().unwrap();
            c.kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
            c.s3 = Some(Arc::new(S3Store::new(
                vec![format!("http://{addr}")],
                "kv-test-bucket",
                "us-east-1",
                s3_creds(),
            )));
        }
        let mut buf = vec![0u8; 3 * 8];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 3, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        let mut job = make_put_job(&inner, keys);
        job.deadline = Instant::now() + Duration::from_millis(200);
        let comp =
            tokio::time::timeout(Duration::from_secs(3), put::run_put_job(inner.clone(), job))
                .await
                .unwrap();
        assert_eq!(comp.failures, vec![FAIL_OK, FAIL_CONFIG, FAIL_CANCELLED]);
        assert_eq!(comp.ok, vec![true, false, false]);
        assert_eq!(comp.bytes, 8);
        {
            let ctrl = inner.control.lock().unwrap();
            assert_eq!(ctrl.pending_publishes.len(), 1);
            assert_eq!(ctrl.pending_publishes[0].1.key, kids[0]);
            let rel: Vec<String> = ctrl
                .pending_releases
                .iter()
                .map(|(_, k)| k.clone())
                .collect();
            assert_eq!(rel, vec![kids[1].clone(), kids[2].clone()]);
        }
        assert_eq!(inner.presence.read().unwrap().own_write_count(), 1);
        assert!(inner.metrics.config_error_count() >= 1);
        let now_s = mono_now_ms() as f64 / 1000.0;
        // DP-02: config errors and cancellations are not breaker samples.
        assert_eq!(
            inner.write_breaker.lock().unwrap().window_counts(now_s).1,
            0
        );
        assert!(inner.metrics.write_rows_error.load(Ordering::Relaxed) >= 1);
        assert!(inner.metrics.write_rows_cancelled.load(Ordering::Relaxed) >= 1);
    }

    #[derive(Clone)]
    struct FullReq {
        method: String,
        path: String,
        headers: BTreeMap<String, String>,
        body: Vec<u8>,
    }

    struct FullResp {
        status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
        delay: Option<Duration>,
    }

    impl FullResp {
        fn new(status: u16) -> Self {
            Self {
                status,
                headers: Vec::new(),
                body: Vec::new(),
                delay: None,
            }
        }
        fn header(mut self, k: &str, v: impl Into<String>) -> Self {
            self.headers.push((k.to_string(), v.into()));
            self
        }
        fn body(mut self, b: Vec<u8>) -> Self {
            self.body = b;
            self
        }
        fn delay(mut self, d: Duration) -> Self {
            self.delay = Some(d);
            self
        }
    }

    async fn read_http_request_full(s: &mut TcpStream) -> FullReq {
        let bytes = read_http_request(s).await;
        let head_end = bytes
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|p| p + 4)
            .unwrap_or(bytes.len());
        let text = String::from_utf8_lossy(&bytes[..head_end.min(bytes.len())]);
        let mut lines = text.lines();
        let first = lines.next().unwrap_or("");
        let mut parts = first.split(' ');
        let method = parts.next().unwrap_or("").to_string();
        let path = parts.next().unwrap_or("").to_string();
        let mut headers = BTreeMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }
        FullReq {
            method,
            path,
            headers,
            body: bytes[head_end.min(bytes.len())..].to_vec(),
        }
    }

    async fn spawn_full_http_server<F>(handler: F) -> (String, Arc<Mutex<Vec<FullReq>>>)
    where
        F: Fn(&FullReq) -> FullResp + Send + Sync + 'static,
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        let handler = Arc::new(handler);
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else {
                    break;
                };
                let handler = handler.clone();
                let seen = seen2.clone();
                tokio::spawn(async move {
                    let rec = read_http_request_full(&mut s).await;
                    seen.lock().unwrap().push(rec.clone());
                    let resp = handler(&rec);
                    if let Some(d) = resp.delay {
                        tokio::time::sleep(d).await;
                    }
                    let reason = match resp.status {
                        200 => "OK",
                        206 => "Partial Content",
                        404 => "Not Found",
                        409 => "Conflict",
                        500 => "Internal Server Error",
                        501 => "Not Implemented",
                        _ => "Status",
                    };
                    let mut head = format!("HTTP/1.1 {} {}\r\n", resp.status, reason);
                    let mut has_cl = false;
                    for (k, v) in &resp.headers {
                        if k.eq_ignore_ascii_case("content-length") {
                            has_cl = true;
                        }
                        head.push_str(&format!("{k}: {v}\r\n"));
                    }
                    if !has_cl {
                        head.push_str(&format!("Content-Length: {}\r\n", resp.body.len()));
                    }
                    head.push_str("Connection: close\r\n\r\n");
                    let _ = s.write_all(head.as_bytes()).await;
                    let _ = s.write_all(&resp.body).await;
                });
            }
        });
        (format!("http://{addr}"), seen)
    }

    fn parse_rdma_buffer(buffer: &str) -> (usize, usize) {
        let parts: Vec<&str> = buffer.split(':').collect();
        assert_eq!(parts.len(), 4, "buffer header {buffer}");
        assert_eq!(parts[0], "dram");
        let addr = match parts[2].strip_prefix("0x") {
            Some(hex) => usize::from_str_radix(hex, 16).unwrap(),
            None => parts[2].parse::<usize>().unwrap(),
        };
        let len = parts[3].parse::<usize>().unwrap();
        (addr, len)
    }

    fn cfg_with_rdma(timeout_ms: u64, margin_ms: u64) -> Value {
        let mut cfg = base_cfg();
        cfg["rdma"] = json!({
            "enabled": true,
            "transfer_timeout_ms": timeout_ms,
            "release_margin_ms": margin_ms
        });
        cfg
    }

    fn setup_get_engine(
        cfg: Value,
        endpoint: String,
        rows: usize,
        buf: &mut Vec<u8>,
    ) -> (Engine, Arc<EngineInner>) {
        let engine = make_engine_v(cfg);
        let inner = engine.inner.clone();
        inner.ready.store(true, Ordering::SeqCst);
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![endpoint],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        *buf = vec![0u8; rows * 8];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), rows, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        inner.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::new()));
        (engine, inner)
    }

    #[derive(Clone, Copy)]
    enum MockPart {
        RdmaOk,
        NoReply,
        Reply501,
        Mismatch,
        NoEtag,
        Status(u16),
        Delay(Duration),
    }

    #[derive(Clone, Copy)]
    enum MockComplete {
        Ok,
        Status(u16),
        Delay(Duration),
    }

    async fn spawn_mpu_s3(
        create_status: u16,
        part: MockPart,
        complete: MockComplete,
    ) -> (String, Arc<Mutex<Vec<FullReq>>>, Arc<Mutex<Vec<Vec<u8>>>>) {
        let parts = Arc::new(Mutex::new(Vec::new()));
        let parts2 = parts.clone();
        let (url, seen) = spawn_full_http_server(move |req| {
            let query = req
                .path
                .split_once('?')
                .map(|(_, q)| q)
                .unwrap_or("");
            if req.method == "POST" && query == "uploads=" {
                if create_status != 200 {
                    return FullResp::new(create_status);
                }
                return FullResp::new(200).body(
                    b"<InitiateMultipartUploadResult><UploadId>up-1</UploadId></InitiateMultipartUploadResult>"
                        .to_vec(),
                );
            }
            if req.method == "PUT" && query.contains("partNumber=1") {
                let buf_h = match req.headers.get("x-rustfs-nixl-buffer") {
                    Some(h) => h.clone(),
                    None => return FullResp::new(200),
                };
                let (addr, len) = parse_rdma_buffer(&buf_h);
                let data =
                    unsafe { std::slice::from_raw_parts(addr as *const u8, len).to_vec() };
                parts2.lock().unwrap().push(data);
                return match part {
                    MockPart::RdmaOk => FullResp::new(200)
                        .header("etag", "\"etag-1\"")
                        .header("x-amz-rdma-reply", "200")
                        .header("x-amz-rdma-bytes-transferred", len.to_string()),
                    MockPart::NoReply => FullResp::new(200)
                        .header("etag", "\"etag-1\"")
                        .header("x-amz-rdma-bytes-transferred", len.to_string()),
                    MockPart::Reply501 => FullResp::new(200)
                        .header("etag", "\"etag-1\"")
                        .header("x-amz-rdma-reply", "501")
                        .header("x-amz-rdma-bytes-transferred", len.to_string()),
                    MockPart::Mismatch => FullResp::new(200)
                        .header("etag", "\"etag-1\"")
                        .header("x-amz-rdma-reply", "200")
                        .header("x-amz-rdma-bytes-transferred", (len - 1).to_string()),
                    MockPart::NoEtag => FullResp::new(200)
                        .header("x-amz-rdma-reply", "200")
                        .header("x-amz-rdma-bytes-transferred", len.to_string()),
                    MockPart::Status(s) => FullResp::new(s),
                    MockPart::Delay(d) => FullResp::new(200)
                        .header("etag", "\"etag-1\"")
                        .header("x-amz-rdma-reply", "200")
                        .header("x-amz-rdma-bytes-transferred", len.to_string())
                        .delay(d),
                };
            }
            if req.method == "POST" && query.starts_with("uploadId=") {
                return match complete {
                    MockComplete::Ok => {
                        FullResp::new(200).body(b"<CompleteMultipartUploadResult/>".to_vec())
                    }
                    MockComplete::Status(s) => FullResp::new(s),
                    MockComplete::Delay(d) => FullResp::new(200).delay(d),
                };
            }
            if req.method == "DELETE" && query.starts_with("uploadId=") {
                return FullResp::new(200);
            }
            if req.method == "PUT" && query.is_empty() {
                return FullResp::new(200);
            }
            FullResp::new(404)
        })
        .await;
        (url, seen, parts)
    }

    fn setup_put_engine(
        cfg: Value,
        endpoint: String,
        rows: usize,
        buf: &mut Vec<u8>,
        transport: Option<Arc<dyn crate::rdma::RdmaTransport>>,
    ) -> (Engine, Arc<EngineInner>) {
        let engine = make_engine_v(cfg);
        let inner = engine.inner.clone();
        inner.ready.store(true, Ordering::SeqCst);
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![endpoint],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        *buf = vec![0u8; rows * 8];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), rows, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        if let Some(t) = transport {
            inner.set_rdma_transport(t);
        }
        (engine, inner)
    }

    async fn attach_granted_kvcat(inner: &Arc<EngineInner>, n_grants: usize) {
        let results = vec!["\"granted\""; n_grants].join(",");
        let body = format!("{{\"results\":[{results}]}}").into_bytes();
        let (kv_url, _seen) = spawn_http_server(move |req| {
            if req.path.contains("/claim") {
                (200, body.clone())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        inner.control.lock().unwrap().kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
    }

    fn put_pattern() -> Vec<u8> {
        (0..8).map(|i| 0xA0u8 + i as u8).collect()
    }

    #[tokio::test]
    async fn rdma_put_multipart_happy_path_stages_part_and_publishes() {
        let pattern = put_pattern();
        let (url, seen, parts) = spawn_mpu_s3(200, MockPart::RdmaOk, MockComplete::Ok).await;
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(
            cfg_with_rdma(1000, 100),
            url,
            1,
            &mut buf,
            Some(Arc::new(crate::rdma::SimulatedRdmaTransport::new())),
        );
        buf.copy_from_slice(&pattern);
        attach_granted_kvcat(&inner, 1).await;
        let keys = vec![offload_key(1)];
        let kid = key_id_string(&keys[0]).unwrap();
        let job = make_put_job(&inner, keys);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(comp.ok, vec![true]);
        assert_eq!(comp.bytes, 8);
        assert_eq!(comp.release_token, 0);
        assert_eq!(parts.lock().unwrap().len(), 1);
        assert_eq!(parts.lock().unwrap()[0], pattern);
        assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.rdma_put_bytes.load(Ordering::Relaxed), 8);
        assert_eq!(inner.metrics.rdma_put_fallbacks.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.rdma_put_declines.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.rdma_put_uncertain.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 8);
        let stats = inner.stats_map();
        assert_eq!(stats.get("rdma_put_objects"), Some(&1.0));
        assert_eq!(stats.get("rdma_put_bytes"), Some(&8.0));
        assert_eq!(stats.get("rdma_mode"), Some(&2.0));
        {
            let ctrl = inner.control.lock().unwrap();
            assert_eq!(ctrl.pending_publishes.len(), 1);
            assert_eq!(ctrl.pending_publishes[0].1.key, kid);
            assert!(ctrl.pending_releases.is_empty());
        }
        let ns_id = inner.current_ns_id();
        let recs = seen.lock().unwrap();
        assert_eq!(recs.len(), 3);
        // CreateMultipartUpload: signed metadata and empty body.
        assert_eq!(recs[0].method, "POST");
        assert!(recs[0].path.starts_with("/kv-test-bucket/"));
        assert!(recs[0].path.contains("?uploads="));
        assert!(recs[0].body.is_empty());
        assert_eq!(
            recs[0].headers.get("x-amz-meta-kv-ns").map(String::as_str),
            Some(ns_id.as_str())
        );
        // UploadPart via RDMA: empty body, three signed NIXL headers.
        assert_eq!(recs[1].method, "PUT");
        assert!(recs[1].path.contains("partNumber=1"));
        assert!(recs[1].path.contains("uploadId=up-1"));
        assert!(recs[1].body.is_empty());
        assert_eq!(
            recs[1].headers.get("content-length").map(String::as_str),
            Some("0")
        );
        assert_eq!(
            recs[1]
                .headers
                .get("x-rustfs-nixl-agent")
                .map(String::as_str),
            Some("sim")
        );
        assert_eq!(
            recs[1]
                .headers
                .get("x-rustfs-nixl-metadata")
                .map(String::as_str),
            Some("c2ltLW1k")
        );
        assert!(recs[1]
            .headers
            .get("x-rustfs-nixl-buffer")
            .unwrap()
            .starts_with("dram:0:0x"));
        let (p1, q1) = recs[1].path.split_once('?').unwrap();
        let verified = kvs3_common::s3::sigv4::verify_request(
            "PUT",
            p1,
            q1,
            &recs[1].headers,
            &recs[1].body,
            &s3_creds(),
            "us-east-1",
            kvs3_common::s3::sigv4::epoch_now(),
            300,
        );
        assert!(verified.is_ok(), "upload part signature: {verified:?}");
        let parsed = verified.unwrap();
        for h in [
            "x-rustfs-nixl-agent",
            "x-rustfs-nixl-metadata",
            "x-rustfs-nixl-buffer",
        ] {
            assert!(parsed.signed_headers.iter().any(|s| s == h), "{h}");
        }
        // CompleteMultipartUpload with ETag XML.
        assert_eq!(recs[2].method, "POST");
        assert!(recs[2].path.contains("uploadId=up-1"));
        assert!(recs[2].headers.get("content-type").map(String::as_str) == Some("application/xml"));
        let xml = String::from_utf8_lossy(&recs[2].body).to_string();
        assert!(xml.contains("<PartNumber>1</PartNumber>"));
        assert!(xml.contains("etag-1"));
        assert!(!recs.iter().any(|r| r.method == "DELETE"));
    }

    #[tokio::test]
    async fn rdma_put_declined_aborts_and_falls_back_to_http() {
        for part in [
            MockPart::NoReply,
            MockPart::Reply501,
            MockPart::Mismatch,
            MockPart::NoEtag,
        ] {
            let pattern = put_pattern();
            let (url, seen, _parts) = spawn_mpu_s3(200, part, MockComplete::Ok).await;
            let mut buf = Vec::new();
            let (_engine, inner) = setup_put_engine(
                cfg_with_rdma(1000, 100),
                url,
                1,
                &mut buf,
                Some(Arc::new(crate::rdma::SimulatedRdmaTransport::new())),
            );
            buf.copy_from_slice(&pattern);
            attach_granted_kvcat(&inner, 1).await;
            let keys = vec![offload_key(2)];
            let kid = key_id_string(&keys[0]).unwrap();
            let job = make_put_job(&inner, keys);
            let comp = put::run_put_job(inner.clone(), job).await;
            assert_eq!(comp.failures, vec![FAIL_OK]);
            assert_eq!(comp.ok, vec![true]);
            assert_eq!(comp.bytes, 8);
            assert_eq!(comp.release_token, 0);
            assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 0);
            assert_eq!(inner.metrics.rdma_put_declines.load(Ordering::Relaxed), 1);
            assert_eq!(inner.metrics.rdma_put_fallbacks.load(Ordering::Relaxed), 1);
            assert_eq!(inner.metrics.rdma_put_uncertain.load(Ordering::Relaxed), 0);
            assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 8);
            // RDMA UploadPart attempt + plain HTTP fallback attempt both count.
            assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 2);
            assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 16);
            assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 0);
            assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 1);
            assert_eq!(inner.metrics.put_durable_objects.load(Ordering::Relaxed), 0);
            assert_eq!(inner.stats_map().get("put_physical_wa"), Some(&2.0));
            {
                let ctrl = inner.control.lock().unwrap();
                assert_eq!(ctrl.pending_publishes.len(), 1);
                assert_eq!(ctrl.pending_publishes[0].1.key, kid);
            }
            let recs = seen.lock().unwrap();
            assert_eq!(recs.len(), 4);
            assert_eq!(recs[0].method, "POST");
            assert_eq!(recs[1].method, "PUT");
            assert!(recs[1].path.contains("partNumber=1"));
            assert!(recs[1].body.is_empty());
            assert_eq!(recs[2].method, "DELETE");
            assert!(recs[2].path.contains("uploadId=up-1"));
            assert_eq!(recs[3].method, "PUT");
            assert!(!recs[3].path.contains('?'));
            assert_eq!(recs[3].body, pattern);
            assert!(!recs[3].headers.contains_key("x-rustfs-nixl-buffer"));
            assert!(!recs
                .iter()
                .any(|r| r.method == "POST" && r.path.contains("uploadId=")));
        }
    }

    #[tokio::test]
    async fn rdma_put_complete_uncertain_does_not_fallback() {
        for (complete, put_timeout) in [
            (MockComplete::Status(500), 1000u64),
            (MockComplete::Delay(Duration::from_millis(300)), 40u64),
        ] {
            let pattern = put_pattern();
            let (url, seen, _parts) = spawn_mpu_s3(200, MockPart::RdmaOk, complete).await;
            let mut cfg = cfg_with_rdma(50, 10);
            cfg["io"]["put_timeout_ms"] = json!(put_timeout);
            let mut buf = Vec::new();
            let (_engine, inner) = setup_put_engine(
                cfg,
                url,
                1,
                &mut buf,
                Some(Arc::new(crate::rdma::SimulatedRdmaTransport::new())),
            );
            buf.copy_from_slice(&pattern);
            attach_granted_kvcat(&inner, 1).await;
            let keys = vec![offload_key(3)];
            let job = make_put_job(&inner, keys);
            let comp = put::run_put_job(inner.clone(), job).await;
            assert_eq!(comp.failures, vec![FAIL_TRANSIENT]);
            assert_eq!(comp.ok, vec![false]);
            assert_eq!(comp.bytes, 0);
            assert_eq!(comp.release_token, 0);
            assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 0);
            assert_eq!(inner.metrics.rdma_put_fallbacks.load(Ordering::Relaxed), 0);
            assert_eq!(inner.metrics.rdma_put_uncertain.load(Ordering::Relaxed), 1);
            assert!(inner.control.lock().unwrap().pending_publishes.is_empty());
            let recs = seen.lock().unwrap();
            assert!(recs
                .iter()
                .any(|r| r.method == "DELETE" && r.path.contains("uploadId=up-1")));
            assert!(!recs
                .iter()
                .any(|r| r.method == "PUT" && !r.path.contains('?')));
        }
    }

    #[tokio::test]
    async fn rdma_put_complete_4xx_aborts_and_falls_back_to_http() {
        let pattern = put_pattern();
        let (url, seen, _parts) =
            spawn_mpu_s3(200, MockPart::RdmaOk, MockComplete::Status(404)).await;
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(
            cfg_with_rdma(1000, 100),
            url,
            1,
            &mut buf,
            Some(Arc::new(crate::rdma::SimulatedRdmaTransport::new())),
        );
        buf.copy_from_slice(&pattern);
        attach_granted_kvcat(&inner, 1).await;
        let keys = vec![offload_key(4)];
        let job = make_put_job(&inner, keys);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(comp.bytes, 8);
        assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.rdma_put_fallbacks.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.rdma_put_uncertain.load(Ordering::Relaxed), 0);
        let recs = seen.lock().unwrap();
        let delete_pos = recs.iter().position(|r| r.method == "DELETE").unwrap();
        let fallback_pos = recs
            .iter()
            .position(|r| r.method == "PUT" && !r.path.contains('?'))
            .unwrap();
        assert!(delete_pos < fallback_pos);
        assert_eq!(recs[fallback_pos].body, pattern);
    }

    #[tokio::test]
    async fn rdma_put_uncertain_waits_then_aborts_and_falls_back() {
        for (part, put_timeout) in [
            (MockPart::Status(500), 1000u64),
            (MockPart::Delay(Duration::from_millis(300)), 40u64),
        ] {
            let pattern = put_pattern();
            let (url, seen, _parts) = spawn_mpu_s3(200, part, MockComplete::Ok).await;
            let mut cfg = cfg_with_rdma(50, 10);
            cfg["io"]["put_timeout_ms"] = json!(put_timeout);
            let mut buf = Vec::new();
            let (_engine, inner) = setup_put_engine(
                cfg,
                url,
                1,
                &mut buf,
                Some(Arc::new(crate::rdma::SimulatedRdmaTransport::new())),
            );
            buf.copy_from_slice(&pattern);
            attach_granted_kvcat(&inner, 1).await;
            let keys = vec![offload_key(5)];
            let job = make_put_job(&inner, keys);
            let t0 = Instant::now();
            let comp = put::run_put_job(inner.clone(), job).await;
            let elapsed = t0.elapsed();
            assert!(
                elapsed >= Duration::from_millis(60),
                "uncertain wait not honored: {elapsed:?}"
            );
            assert_eq!(comp.failures, vec![FAIL_OK]);
            assert_eq!(comp.ok, vec![true]);
            assert_eq!(comp.bytes, 8);
            assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 0);
            assert_eq!(inner.metrics.rdma_put_uncertain.load(Ordering::Relaxed), 1);
            assert_eq!(inner.metrics.rdma_put_fallbacks.load(Ordering::Relaxed), 1);
            assert_eq!(inner.metrics.rdma_put_declines.load(Ordering::Relaxed), 0);
            let recs = seen.lock().unwrap();
            let delete_pos = recs.iter().position(|r| r.method == "DELETE").unwrap();
            let fallback_pos = recs
                .iter()
                .position(|r| r.method == "PUT" && !r.path.contains('?'))
                .unwrap();
            assert!(delete_pos < fallback_pos);
            assert_eq!(recs[fallback_pos].body, pattern);
        }
    }

    #[tokio::test]
    async fn rdma_put_create_failure_falls_back_without_upload_part() {
        let pattern = put_pattern();
        let (url, seen, _parts) = spawn_mpu_s3(404, MockPart::RdmaOk, MockComplete::Ok).await;
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(
            cfg_with_rdma(1000, 100),
            url,
            1,
            &mut buf,
            Some(Arc::new(crate::rdma::SimulatedRdmaTransport::new())),
        );
        buf.copy_from_slice(&pattern);
        attach_granted_kvcat(&inner, 1).await;
        let keys = vec![offload_key(6)];
        let job = make_put_job(&inner, keys);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(comp.bytes, 8);
        assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.rdma_put_fallbacks.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.rdma_put_declines.load(Ordering::Relaxed), 0);
        let recs = seen.lock().unwrap();
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0].method, "POST");
        assert!(recs[0].path.contains("uploads="));
        assert_eq!(recs[1].method, "PUT");
        assert!(!recs[1].path.contains('?'));
        assert_eq!(recs[1].body, pattern);
        assert!(!recs.iter().any(|r| r.path.contains("partNumber=")));
        assert!(!recs.iter().any(|r| r.method == "DELETE"));
    }

    #[tokio::test]
    async fn rdma_put_header_failure_falls_back_to_http() {
        let pattern = put_pattern();
        let (url, seen, _parts) = spawn_mpu_s3(200, MockPart::RdmaOk, MockComplete::Ok).await;
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(
            cfg_with_rdma(1000, 100),
            url,
            1,
            &mut buf,
            Some(Arc::new(crate::rdma::SimulatedRdmaTransport::failing())),
        );
        buf.copy_from_slice(&pattern);
        attach_granted_kvcat(&inner, 1).await;
        let keys = vec![offload_key(7)];
        let job = make_put_job(&inner, keys);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.rdma_put_fallbacks.load(Ordering::Relaxed), 1);
        let recs = seen.lock().unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].method, "PUT");
        assert_eq!(recs[0].body, pattern);
        assert!(!recs[0].headers.contains_key("x-rustfs-nixl-buffer"));
    }

    #[tokio::test]
    async fn transport_mode_http_and_get_put_use_http_only() {
        let cases: Vec<(Value, u64, bool)> = vec![
            (json!({"mode": "http"}), 0, false),
            (json!({"mode": "http", "enabled": true}), 0, false),
            (json!({"mode": "get"}), 1, true),
            (json!({"enabled": true, "put_enabled": false}), 1, true),
            (json!({"enabled": false}), 0, false),
        ];
        for (rdma, mode_code, get_transport) in cases {
            let pattern = put_pattern();
            let (url, seen, _parts) = spawn_mpu_s3(200, MockPart::RdmaOk, MockComplete::Ok).await;
            let mut cfg = base_cfg();
            cfg["rdma"] = rdma.clone();
            let mut buf = Vec::new();
            let (_engine, inner) = setup_put_engine(
                cfg,
                url,
                1,
                &mut buf,
                Some(Arc::new(crate::rdma::SimulatedRdmaTransport::new())),
            );
            buf.copy_from_slice(&pattern);
            attach_granted_kvcat(&inner, 1).await;
            assert!(!inner.rdma_put_enabled(), "rdma={rdma}");
            assert_eq!(
                inner.get_rdma_transport().is_some(),
                get_transport,
                "rdma={rdma}"
            );
            assert_eq!(
                inner.stats_map().get("rdma_mode"),
                Some(&(mode_code as f64))
            );
            if mode_code == 0 {
                assert!(crate::rdma::create_transport(&inner.cfg, 0x1000, 64).is_none());
            }
            let keys = vec![offload_key(8)];
            let job = make_put_job(&inner, keys);
            let comp = put::run_put_job(inner.clone(), job).await;
            assert_eq!(comp.failures, vec![FAIL_OK]);
            assert_eq!(comp.bytes, 8);
            assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 0);
            assert_eq!(inner.metrics.rdma_put_fallbacks.load(Ordering::Relaxed), 0);
            let recs = seen.lock().unwrap();
            assert_eq!(recs.len(), 1, "rdma={rdma}");
            assert_eq!(recs[0].method, "PUT");
            assert!(!recs[0].path.contains('?'));
            assert_eq!(recs[0].body, pattern);
            assert!(!recs[0].headers.contains_key("x-rustfs-nixl-buffer"));
        }
    }

    #[tokio::test]
    async fn transport_mode_http_and_get_gate_rdma_get_headers() {
        for (rdma, rdma_headers_expected) in [
            (json!({"mode": "http", "enabled": true}), false),
            (json!({"mode": "get"}), true),
        ] {
            let body: Vec<u8> = (0..8).map(|i| 0x70u8 + i as u8).collect();
            let mut cfg = base_cfg();
            cfg["rdma"] = rdma.clone();
            let engine = make_engine_v(cfg);
            let inner = engine.inner.clone();
            let k = offload_key(35);
            let kid = key_id_string(&k).unwrap();
            let ns_id = inner.current_ns_id();
            let body_srv = body.clone();
            let ns_srv = ns_id.clone();
            let kid_srv = kid.clone();
            let (url, seen) = spawn_full_http_server(move |req| {
                if req.headers.contains_key("x-rustfs-nixl-buffer") {
                    let buf_h = req.headers.get("x-rustfs-nixl-buffer").unwrap();
                    let (addr, len) = parse_rdma_buffer(buf_h);
                    assert_eq!(len, body_srv.len());
                    unsafe {
                        std::ptr::copy_nonoverlapping(body_srv.as_ptr(), addr as *mut u8, len);
                    }
                    let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
                    FullResp::new(200)
                        .header("Content-Length", "0")
                        .header("x-amz-rdma-reply", "200")
                        .header("x-amz-rdma-bytes-transferred", body_srv.len().to_string())
                        .header("x-amz-meta-kv-ns", ns_srv.clone())
                        .header("x-amz-meta-kv-key", kid_srv.clone())
                        .header("x-amz-meta-kv-parent", "-")
                        .header("x-amz-meta-kv-xxh3", xxh)
                } else {
                    let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
                    FullResp::new(200)
                        .header("Content-Length", body_srv.len().to_string())
                        .header("x-amz-meta-kv-ns", ns_srv.clone())
                        .header("x-amz-meta-kv-key", kid_srv.clone())
                        .header("x-amz-meta-kv-parent", "-")
                        .header("x-amz-meta-kv-xxh3", xxh)
                        .body(body_srv.clone())
                }
            })
            .await;
            inner.ready.store(true, Ordering::SeqCst);
            inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
                vec![url],
                "kv-test-bucket",
                "us-east-1",
                s3_creds(),
            )));
            let mut buf = vec![0u8; 8];
            let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
            *inner.slot_region.write().unwrap() = Some(region);
            inner.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::new()));
            let job = make_get_job(&inner, vec![k]);
            let comp = get::run_get_job(inner.clone(), job).await;
            assert_eq!(comp.failures, vec![FAIL_OK], "rdma={rdma}");
            assert_eq!(comp.release_token, 0);
            assert_eq!(&buf[..8], &body[..]);
            let recs = seen.lock().unwrap();
            assert_eq!(recs.len(), 1);
            assert_eq!(
                recs[0].headers.contains_key("x-rustfs-nixl-buffer"),
                rdma_headers_expected,
                "rdma={rdma}"
            );
            let expected_rdma_get = if rdma_headers_expected { 1 } else { 0 };
            assert_eq!(
                inner.metrics.rdma_get_objects.load(Ordering::Relaxed),
                expected_rdma_get
            );
            assert_eq!(inner.metrics.rdma_fallbacks.load(Ordering::Relaxed), 0);
        }
    }

    #[tokio::test]
    async fn rdma_get_happy_path_writes_slot_and_signs_headers() {
        let body: Vec<u8> = (0..8).map(|i| 0xA0u8 + i as u8).collect();
        let engine = make_engine_v(cfg_with_rdma(1000, 100));
        let inner = engine.inner.clone();
        let k = offload_key(21);
        let kid = key_id_string(&k).unwrap();
        let ns_id = inner.current_ns_id();
        let body_srv = body.clone();
        let ns_srv = ns_id.clone();
        let kid_srv = kid.clone();
        let (url, seen) = spawn_full_http_server(move |req| {
            let buf_h = req
                .headers
                .get("x-rustfs-nixl-buffer")
                .expect("rdma buffer header");
            let (addr, len) = parse_rdma_buffer(buf_h);
            assert_eq!(len, body_srv.len());
            unsafe {
                std::ptr::copy_nonoverlapping(body_srv.as_ptr(), addr as *mut u8, len);
            }
            let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
            FullResp::new(200)
                .header("Content-Length", "0")
                .header("x-amz-rdma-reply", "200")
                .header("x-amz-rdma-bytes-transferred", body_srv.len().to_string())
                .header("x-amz-meta-kv-ns", ns_srv.clone())
                .header("x-amz-meta-kv-key", kid_srv.clone())
                .header("x-amz-meta-kv-parent", "-")
                .header("x-amz-meta-kv-xxh3", xxh)
        })
        .await;
        inner.ready.store(true, Ordering::SeqCst);
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![url],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        let mut buf = vec![0u8; 8];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        inner.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::new()));
        let job = make_get_job(&inner, vec![k]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(comp.ok, vec![true]);
        assert_eq!(comp.bytes, 8);
        assert_eq!(comp.release_token, 0);
        assert_eq!(&buf[..8], &body[..]);
        assert_eq!(inner.metrics.rdma_get_objects.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.rdma_get_bytes.load(Ordering::Relaxed), 8);
        assert_eq!(inner.metrics.zero_copy_objects.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.rdma_fallbacks.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.rdma_declines.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.rdma_uncertain.load(Ordering::Relaxed), 0);
        assert!(engine.released_tokens().is_empty());
        let stats = inner.stats_map();
        assert_eq!(stats.get("rdma_get_objects"), Some(&1.0));
        assert_eq!(stats.get("rdma_get_bytes"), Some(&8.0));
        assert_eq!(stats.get("rdma_enabled"), Some(&1.0));
        let records = seen.lock().unwrap();
        assert_eq!(records.len(), 1);
        let rec = &records[0];
        assert_eq!(rec.method, "GET");
        assert_eq!(
            rec.headers.get("x-rustfs-nixl-agent").map(String::as_str),
            Some("sim")
        );
        assert_eq!(
            rec.headers
                .get("x-rustfs-nixl-metadata")
                .map(String::as_str),
            Some("c2ltLW1k")
        );
        assert!(rec
            .headers
            .get("x-rustfs-nixl-buffer")
            .unwrap()
            .starts_with("dram:0:0x"));
        let verified = kvs3_common::s3::sigv4::verify_request(
            "GET",
            &rec.path,
            "",
            &rec.headers,
            &rec.body,
            &s3_creds(),
            "us-east-1",
            kvs3_common::s3::sigv4::epoch_now(),
            300,
        );
        assert!(
            verified.is_ok(),
            "RDMA headers must be signed: {verified:?}"
        );
        let parsed = verified.unwrap();
        for h in [
            "x-rustfs-nixl-agent",
            "x-rustfs-nixl-metadata",
            "x-rustfs-nixl-buffer",
        ] {
            assert!(
                parsed.signed_headers.iter().any(|s| s == h),
                "header {h} missing from signed headers {:?}",
                parsed.signed_headers
            );
        }
    }

    #[tokio::test]
    async fn rdma_get_validation_failures_are_corrupt_without_release_token() {
        let body: Vec<u8> = (0..8).map(|i| 0x30u8 + i as u8).collect();
        for case in 0..2 {
            let engine = make_engine_v(cfg_with_rdma(1000, 100));
            let inner = engine.inner.clone();
            let k = offload_key(22 + case as u8);
            let kid = key_id_string(&k).unwrap();
            let ns_id = inner.current_ns_id();
            let body_srv = body.clone();
            let ns_srv = ns_id.clone();
            let kid_srv = kid.clone();
            let (url, _seen) = spawn_full_http_server(move |req| {
                let buf_h = req.headers.get("x-rustfs-nixl-buffer").unwrap();
                let (addr, len) = parse_rdma_buffer(buf_h);
                let content = if case == 0 {
                    vec![0xEEu8; len]
                } else {
                    body_srv.clone()
                };
                unsafe {
                    std::ptr::copy_nonoverlapping(content.as_ptr(), addr as *mut u8, len);
                }
                let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
                let bt = if case == 0 { "8" } else { "7" };
                FullResp::new(200)
                    .header("Content-Length", "0")
                    .header("x-amz-rdma-reply", "200")
                    .header("x-amz-rdma-bytes-transferred", bt)
                    .header("x-amz-meta-kv-ns", ns_srv.clone())
                    .header("x-amz-meta-kv-key", kid_srv.clone())
                    .header("x-amz-meta-kv-parent", "-")
                    .header("x-amz-meta-kv-xxh3", xxh)
            })
            .await;
            inner.ready.store(true, Ordering::SeqCst);
            inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
                vec![url],
                "kv-test-bucket",
                "us-east-1",
                s3_creds(),
            )));
            let mut buf = vec![0u8; 8];
            let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
            *inner.slot_region.write().unwrap() = Some(region);
            inner.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::new()));
            let job = make_get_job(&inner, vec![k]);
            let comp = get::run_get_job(inner.clone(), job).await;
            assert_eq!(comp.failures, vec![FAIL_CORRUPT], "case {case}");
            assert_eq!(comp.release_token, 0);
            assert_eq!(inner.metrics.rdma_uncertain.load(Ordering::Relaxed), 0);
            let (reason_expected, reason) = {
                let ctrl = inner.control.lock().unwrap();
                assert_eq!(ctrl.report_buf.corrupt.len(), 1, "case {case}");
                let reason = ctrl.report_buf.corrupt[0].reason.clone();
                drop(ctrl);
                assert!(inner
                    .presence
                    .read()
                    .unwrap()
                    .is_absent(&kid, mono_now_ms()));
                (if case == 0 { "xxh3" } else { "len" }, reason)
            };
            assert_eq!(reason, reason_expected, "case {case}");
        }
    }

    #[tokio::test]
    async fn rdma_ignored_headers_fall_back_to_http_body() {
        let body: Vec<u8> = (0..8).map(|i| 0x40u8 + i as u8).collect();
        let engine = make_engine_v(cfg_with_rdma(1000, 100));
        let inner = engine.inner.clone();
        let k = offload_key(24);
        let kid = key_id_string(&k).unwrap();
        let ns_id = inner.current_ns_id();
        let body_srv = body.clone();
        let (url, seen) = spawn_full_http_server(move |_req| {
            let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
            FullResp::new(200)
                .header("Content-Length", "8")
                .header("x-amz-meta-kv-ns", ns_id.clone())
                .header("x-amz-meta-kv-key", kid.clone())
                .header("x-amz-meta-kv-parent", "-")
                .header("x-amz-meta-kv-xxh3", xxh)
                .body(body_srv.clone())
        })
        .await;
        inner.ready.store(true, Ordering::SeqCst);
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![url],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        let mut buf = vec![0u8; 8];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        inner.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::new()));
        let job = make_get_job(&inner, vec![k]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(comp.release_token, 0);
        assert_eq!(&buf[..8], &body[..]);
        assert_eq!(inner.metrics.rdma_fallbacks.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.rdma_get_objects.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.zero_copy_objects.load(Ordering::Relaxed), 1);
        let records = seen.lock().unwrap();
        assert_eq!(records.len(), 1);
        assert!(records[0].headers.contains_key("x-rustfs-nixl-buffer"));
    }

    #[tokio::test]
    async fn rdma_decline_retries_plain_http_and_succeeds() {
        let body: Vec<u8> = (0..8).map(|i| 0x50u8 + i as u8).collect();
        for decline_status in [501u16, 200u16] {
            let engine = make_engine_v(cfg_with_rdma(1000, 100));
            let inner = engine.inner.clone();
            let k = offload_key(25);
            let kid = key_id_string(&k).unwrap();
            let ns_id = inner.current_ns_id();
            let body_srv = body.clone();
            let ns_srv = ns_id.clone();
            let kid_srv = kid.clone();
            let (url, seen) = spawn_full_http_server(move |req| {
                if req.headers.contains_key("x-rustfs-nixl-buffer") {
                    FullResp::new(decline_status)
                        .header("Content-Length", "0")
                        .header("x-amz-rdma-reply", "501")
                } else {
                    let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
                    FullResp::new(200)
                        .header("Content-Length", "8")
                        .header("x-amz-meta-kv-ns", ns_srv.clone())
                        .header("x-amz-meta-kv-key", kid_srv.clone())
                        .header("x-amz-meta-kv-parent", "-")
                        .header("x-amz-meta-kv-xxh3", xxh)
                        .body(body_srv.clone())
                }
            })
            .await;
            inner.ready.store(true, Ordering::SeqCst);
            inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
                vec![url],
                "kv-test-bucket",
                "us-east-1",
                s3_creds(),
            )));
            let mut buf = vec![0u8; 8];
            let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
            *inner.slot_region.write().unwrap() = Some(region);
            inner.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::new()));
            let job = make_get_job(&inner, vec![k]);
            let comp = get::run_get_job(inner.clone(), job).await;
            assert_eq!(comp.failures, vec![FAIL_OK], "status {decline_status}");
            assert_eq!(comp.release_token, 0);
            assert_eq!(&buf[..8], &body[..]);
            assert_eq!(inner.metrics.rdma_declines.load(Ordering::Relaxed), 1);
            assert_eq!(inner.metrics.rdma_fallbacks.load(Ordering::Relaxed), 1);
            assert_eq!(inner.metrics.rdma_uncertain.load(Ordering::Relaxed), 0);
            {
                let ctrl = inner.control.lock().unwrap();
                assert!(ctrl.report_buf.corrupt.is_empty());
                assert!(ctrl.report_buf.absent.is_empty());
            }
            assert!(!inner
                .presence
                .read()
                .unwrap()
                .is_absent(&kid, mono_now_ms()));
            let records = seen.lock().unwrap();
            assert_eq!(records.len(), 2, "status {decline_status}");
            assert!(records[0].headers.contains_key("x-rustfs-nixl-buffer"));
            assert!(!records[1].headers.contains_key("x-rustfs-nixl-buffer"));
        }
    }

    #[tokio::test]
    async fn rdma_uncertain_timeout_and_500_defer_release_tokens() {
        // Subcase 1: timeout after RDMA headers were sent.
        {
            let (url, _seen) = spawn_full_http_server(|_req| {
                FullResp::new(200)
                    .header("Content-Length", "0")
                    .header("x-amz-rdma-reply", "200")
                    .delay(Duration::from_millis(500))
            })
            .await;
            let mut buf = Vec::new();
            let (engine, inner) = setup_get_engine(cfg_with_rdma(80, 40), url, 1, &mut buf);
            let k = offload_key(30);
            let job = make_get_job(&inner, vec![k]);
            let comp = get::run_get_job(inner.clone(), job).await;
            assert_eq!(comp.failures, vec![FAIL_TRANSIENT]);
            assert_eq!(comp.ok, vec![false]);
            let token = comp.release_token;
            assert_ne!(token, 0);
            assert_eq!(inner.metrics.rdma_uncertain.load(Ordering::Relaxed), 1);
            assert!(engine.released_tokens().is_empty());
            assert_eq!(inner.stats_map().get("rdma_pending_releases"), Some(&1.0));
            inner.await_rdma_releases();
            assert_eq!(engine.released_tokens(), vec![token]);
            assert_eq!(inner.stats_map().get("rdma_pending_releases"), Some(&0.0));
        }
        // Subcase 2: HTTP 500 without an RDMA reply is uncertain.
        {
            let (url, _seen) =
                spawn_full_http_server(|_req| FullResp::new(500).header("Content-Length", "0"))
                    .await;
            let mut buf = Vec::new();
            let (engine, inner) = setup_get_engine(cfg_with_rdma(20, 0), url, 1, &mut buf);
            let k = offload_key(31);
            let job = make_get_job(&inner, vec![k]);
            let comp = get::run_get_job(inner.clone(), job).await;
            assert_eq!(comp.failures, vec![FAIL_TRANSIENT]);
            let token = comp.release_token;
            assert_ne!(token, 0);
            assert_eq!(inner.metrics.rdma_uncertain.load(Ordering::Relaxed), 1);
            tokio::time::sleep(Duration::from_millis(40)).await;
            assert_eq!(engine.released_tokens(), vec![token]);
        }
        // Subcase 3: connection error after RDMA headers were attached.
        {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            drop(listener);
            let mut buf = Vec::new();
            let (engine, inner) =
                setup_get_engine(cfg_with_rdma(20, 0), format!("http://{addr}"), 1, &mut buf);
            let k = offload_key(32);
            let job = make_get_job(&inner, vec![k]);
            let comp = get::run_get_job(inner.clone(), job).await;
            assert_eq!(comp.failures, vec![FAIL_TRANSIENT]);
            let token = comp.release_token;
            assert_ne!(token, 0);
            assert_eq!(inner.metrics.rdma_uncertain.load(Ordering::Relaxed), 1);
            tokio::time::sleep(Duration::from_millis(40)).await;
            assert_eq!(engine.released_tokens(), vec![token]);
        }
    }

    #[tokio::test]
    async fn rdma_deferred_release_await_waits_and_tracks_multiple_tokens() {
        let engine = make_engine_v(cfg_with_rdma(80, 40));
        let inner = engine.inner.clone();
        let t0 = Instant::now();
        assert_eq!(inner.register_rdma_release(), 1);
        assert_eq!(inner.register_rdma_release(), 2);
        assert_eq!(inner.stats_map().get("rdma_pending_releases"), Some(&2.0));
        assert!(inner.take_ready_rdma_releases().is_empty());
        inner.await_rdma_releases();
        assert!(t0.elapsed() >= Duration::from_millis(100));
        assert_eq!(inner.take_ready_rdma_releases(), vec![1, 2]);
        assert_eq!(inner.stats_map().get("rdma_pending_releases"), Some(&0.0));
        // No pending tokens: await returns immediately.
        let t1 = Instant::now();
        inner.await_rdma_releases();
        assert!(t1.elapsed() < Duration::from_millis(50));
    }

    #[tokio::test]
    async fn http_path_failures_never_issue_release_tokens() {
        let (url, _seen) = spawn_full_http_server(|_req| {
            FullResp::new(404)
                .header("Content-Length", "38")
                .body(b"<Error><Code>NoSuchKey</Code></Error>".to_vec())
        })
        .await;
        let engine = make_engine();
        let inner = engine.inner.clone();
        inner.ready.store(true, Ordering::SeqCst);
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![url],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        let mut buf = vec![0u8; 8];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        // No RDMA transport: plain HTTP path.
        let job = make_get_job(&inner, vec![offload_key(33)]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_NOT_FOUND]);
        assert_eq!(comp.release_token, 0);
        assert_eq!(inner.metrics.rdma_uncertain.load(Ordering::Relaxed), 0);
        assert!(engine.released_tokens().is_empty());
    }

    #[tokio::test]
    async fn rdma_header_failure_falls_back_to_plain_http() {
        let body: Vec<u8> = (0..8).map(|i| 0x60u8 + i as u8).collect();
        let engine = make_engine_v(cfg_with_rdma(1000, 100));
        let inner = engine.inner.clone();
        let k = offload_key(34);
        let kid = key_id_string(&k).unwrap();
        let ns_id = inner.current_ns_id();
        let body_srv = body.clone();
        let (url, seen) = spawn_full_http_server(move |_req| {
            let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
            FullResp::new(200)
                .header("Content-Length", "8")
                .header("x-amz-meta-kv-ns", ns_id.clone())
                .header("x-amz-meta-kv-key", kid.clone())
                .header("x-amz-meta-kv-parent", "-")
                .header("x-amz-meta-kv-xxh3", xxh)
                .body(body_srv.clone())
        })
        .await;
        inner.ready.store(true, Ordering::SeqCst);
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![url],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        let mut buf = vec![0u8; 8];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        inner.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::failing()));
        let job = make_get_job(&inner, vec![k]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(comp.release_token, 0);
        assert_eq!(&buf[..8], &body[..]);
        assert_eq!(inner.metrics.rdma_fallbacks.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.rdma_get_objects.load(Ordering::Relaxed), 0);
        let records = seen.lock().unwrap();
        assert_eq!(records.len(), 1);
        assert!(!records[0].headers.contains_key("x-rustfs-nixl-buffer"));
    }

    #[tokio::test]
    async fn rdma_get_zero_length_row_accepts_omitted_bytes_header() {
        // expected_len 0: x-amz-rdma-bytes-transferred may be omitted.
        let engine = make_engine_v({
            let mut cfg = base_cfg();
            cfg["row_bytes"] = json!(0);
            cfg
        });
        let inner = engine.inner.clone();
        let inner_for_ns = inner.clone();
        // Force a zero-byte row region (row_bytes from Engine::new arg is 8,
        // so this exercises the spec path directly through S3Store).
        let _ = inner_for_ns;
        let mut dst = Vec::new();
        let ns_id = inner.current_ns_id();
        let spec = GetSpec {
            expected_len: 0,
            ns_id: &ns_id,
            key_id: "kid",
            parent: "-",
            mac_key: None,
        };
        let empty_xxh = kvs3_common::xxh3::xxh3_hex(&[]);
        let ns_srv = ns_id.clone();
        let xxh_srv = empty_xxh.clone();
        let (_url, _seen) = spawn_full_http_server(move |_req| {
            FullResp::new(200)
                .header("Content-Length", "0")
                .header("x-amz-rdma-reply", "200")
                .header("x-amz-meta-kv-ns", ns_srv.clone())
                .header("x-amz-meta-kv-key", "kid")
                .header("x-amz-meta-kv-parent", "-")
                .header("x-amz-meta-kv-xxh3", xxh_srv.clone())
        })
        .await;
        let s3 = S3Store::new(vec![_url], "kv-test-bucket", "us-east-1", s3_creds());
        let headers = kvs3_common::s3::RdmaHeaders {
            agent: "sim".into(),
            metadata: "c2ltLW1k".into(),
            buffer: "dram:0:0x1000:0".into(),
        };
        let outcome = s3
            .get_into_rdma("kv-test-bucket", "k", &spec, &mut dst, Some(&headers))
            .await;
        let resp = outcome.result.unwrap();
        assert!(resp.rdma);
        assert_eq!(resp.bytes_read, 0);
        assert_eq!(resp.xxh3, empty_xxh);
    }

    fn put_test_engine(
        cfg: Value,
        kv_url: Option<&str>,
        s3_url: &str,
        rows: usize,
    ) -> (Engine, Arc<EngineInner>, Vec<u8>) {
        let engine = make_engine_v(cfg);
        let inner = engine.inner.clone();
        inner.ready.store(true, Ordering::SeqCst);
        {
            let mut c = inner.control.lock().unwrap();
            if let Some(url) = kv_url {
                c.kvcat = Some(Arc::new(KvcatClient::new(url, None)));
            }
            c.s3 = Some(Arc::new(S3Store::new(
                vec![s3_url.to_string()],
                "kv-test-bucket",
                "us-east-1",
                s3_creds(),
            )));
        }
        let rows = rows.max(1);
        let mut buf = vec![0u8; rows * 8];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), rows, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        (engine, inner, buf)
    }

    #[tokio::test]
    async fn write_budget_denied_skips_job_without_breaker_and_counts() {
        let (kv_url, kv_seen) = spawn_http_server(|req| {
            if req.path.ends_with("/claim") {
                (200, br#"{"results":["granted"]}"#.to_vec())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let (s3_url, _s3_seen) = spawn_http_server(|req| {
            if req.method == "PUT" {
                (200, Vec::new())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let mut cfg = base_cfg();
        cfg["write_policy"]["static_rate_bytes_s"] = json!(1);
        cfg["write_policy"]["write_burst_bytes"] = json!(8);
        let (_engine, inner, _buf) = put_test_engine(cfg, Some(&kv_url), &s3_url, 2);
        // First 8-byte job consumes the whole initial bucket (8 -> 0).
        let comp =
            put::run_put_job(inner.clone(), make_put_job(&inner, vec![offload_key(1)])).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(comp.bytes, 8);
        assert_eq!(inner.metrics.write_budget_denied.load(Ordering::Relaxed), 0);
        // A 2-key (16 B) job cannot fit within overdraft: valid keys skip and
        // the invalid key remains FAIL_LOCAL.
        let keys = vec![offload_key(2), b"bad".to_vec()];
        let comp2 = put::run_put_job(inner.clone(), make_put_job(&inner, keys)).await;
        assert_eq!(comp2.failures, vec![FAIL_SKIPPED, FAIL_LOCAL]);
        assert_eq!(comp2.ok, vec![false, false]);
        assert_eq!(comp2.bytes, 0);
        assert_eq!(comp2.release_token, 0);
        assert_eq!(inner.metrics.write_budget_denied.load(Ordering::Relaxed), 1);
        let stats = inner.stats_map();
        assert_eq!(stats.get("write_budget_denied"), Some(&1.0));
        assert_eq!(stats.get("write_budget_enforced"), Some(&1.0));
        // Budget denial is not a storage-layer error.
        let now_s = mono_now_ms() as f64 / 1000.0;
        assert_eq!(
            inner.write_breaker.lock().unwrap().window_counts(now_s).1,
            0
        );
        let claims = kv_seen
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.path.ends_with("/claim"))
            .count();
        assert_eq!(claims, 1);
        assert_eq!(inner.control.lock().unwrap().pending_publishes.len(), 1);
        assert_eq!(inner.budget.lock().unwrap().inflight_write_bytes, 0);
    }

    #[tokio::test]
    async fn write_budget_refunds_unwritten_bytes_on_partial_failure_and_cancel() {
        let keys = vec![offload_key(1), offload_key(2), offload_key(3)];
        let kids: Vec<String> = keys.iter().map(|k| key_id_string(k).unwrap()).collect();
        let (kv_url, _kv_seen) = spawn_http_server(|req| {
            if req.path.ends_with("/claim") {
                (
                    200,
                    br#"{"results":["granted","granted","granted"]}"#.to_vec(),
                )
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let kids_srv = kids.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else {
                    break;
                };
                let kids = kids_srv.clone();
                tokio::spawn(async move {
                    let bytes = read_http_request(&mut s).await;
                    let text = String::from_utf8_lossy(&bytes);
                    let first = text.lines().next().unwrap_or("");
                    let path = first.split(' ').nth(1).unwrap_or("");
                    if path.contains(&kids[0]) {
                        let _ = s
                            .write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            )
                            .await;
                    } else if path.contains(&kids[1]) {
                        let _ = s
                            .write_all(
                                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                            )
                            .await;
                    } else {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        let _ = s
                            .write_all(
                                b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            )
                            .await;
                    }
                });
            }
        });
        let mut cfg = base_cfg();
        cfg["write_policy"]["static_rate_bytes_s"] = json!(1);
        cfg["write_policy"]["write_burst_bytes"] = json!(10_000);
        let (_engine, inner, _buf) =
            put_test_engine(cfg.clone(), Some(&kv_url), &format!("http://{addr}"), 3);
        let mut job = make_put_job(&inner, keys);
        job.deadline = Instant::now() + Duration::from_millis(200);
        let comp =
            tokio::time::timeout(Duration::from_secs(3), put::run_put_job(inner.clone(), job))
                .await
                .unwrap();
        assert_eq!(comp.failures, vec![FAIL_OK, FAIL_CONFIG, FAIL_CANCELLED]);
        assert_eq!(comp.bytes, 8);
        // 24 B reserved, 8 B consumed -> 16 B refunded.
        assert_eq!(
            inner
                .metrics
                .write_budget_refunded_bytes
                .load(Ordering::Relaxed),
            16
        );
        let tokens = inner.budget.lock().unwrap().available_write(mono_now_ms());
        assert!((tokens - (10_000.0 - 8.0)).abs() < 5.0, "tokens={tokens}");

        // Full cancellation refunds the entire reservation.
        let (kv_url2, _kv_seen2) = spawn_http_server(|req| {
            if req.path.ends_with("/claim") {
                (200, br#"{"results":["granted","granted"]}"#.to_vec())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let hang = spawn_hanging_server().await;
        let (_engine2, inner2, _buf2) = put_test_engine(cfg, Some(&kv_url2), &hang, 2);
        let mut job2 = make_put_job(&inner2, vec![offload_key(31), offload_key(32)]);
        job2.deadline = Instant::now() + Duration::from_millis(100);
        let comp2 = tokio::time::timeout(
            Duration::from_secs(3),
            put::run_put_job(inner2.clone(), job2),
        )
        .await
        .unwrap();
        assert!(comp2.failures.iter().all(|f| *f == FAIL_CANCELLED));
        assert_eq!(comp2.bytes, 0);
        assert_eq!(
            inner2
                .metrics
                .write_budget_refunded_bytes
                .load(Ordering::Relaxed),
            16
        );
        let tokens2 = inner2.budget.lock().unwrap().available_write(mono_now_ms());
        assert!((tokens2 - 10_000.0).abs() < 5.0, "tokens2={tokens2}");
    }

    #[tokio::test]
    async fn write_budget_refunded_on_claim_failure_and_next_job_succeeds() {
        let (s3_url, _s3_seen) = spawn_http_server(|req| {
            if req.method == "PUT" {
                (200, Vec::new())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let mut cfg = base_cfg();
        cfg["write_policy"]["static_rate_bytes_s"] = json!(1);
        cfg["write_policy"]["write_burst_bytes"] = json!(8);
        let (_engine, inner, _buf) = put_test_engine(cfg, Some("http://127.0.0.1:1"), &s3_url, 1);
        let comp =
            put::run_put_job(inner.clone(), make_put_job(&inner, vec![offload_key(1)])).await;
        assert_eq!(comp.failures, vec![FAIL_SKIPPED]);
        assert_eq!(comp.bytes, 0);
        assert_eq!(inner.control.lock().unwrap().pending_releases.len(), 1);
        assert_eq!(
            inner
                .metrics
                .write_budget_refunded_bytes
                .load(Ordering::Relaxed),
            8
        );
        let tokens = inner.budget.lock().unwrap().available_write(mono_now_ms());
        assert!(tokens > 7.9 && tokens <= 8.0, "tokens={tokens}");

        // The refunded budget allows a later valid job to take its tokens.
        let (kv_url, _kv_seen) = spawn_http_server(|req| {
            if req.path.ends_with("/claim") {
                (200, br#"{"results":["granted"]}"#.to_vec())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        inner.control.lock().unwrap().kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
        let comp2 =
            put::run_put_job(inner.clone(), make_put_job(&inner, vec![offload_key(2)])).await;
        assert_eq!(comp2.failures, vec![FAIL_OK]);
        assert_eq!(comp2.bytes, 8);
        assert_eq!(
            inner
                .metrics
                .write_budget_refunded_bytes
                .load(Ordering::Relaxed),
            8
        );
    }

    #[tokio::test]
    async fn write_budget_disabled_bypasses_low_budget() {
        let (kv_url, kv_seen) = spawn_http_server(|req| {
            if req.path.ends_with("/claim") {
                (200, br#"{"results":["granted"]}"#.to_vec())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let (s3_url, _s3_seen) = spawn_http_server(|req| {
            if req.method == "PUT" {
                (200, Vec::new())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let mut cfg = base_cfg();
        cfg["write_policy"]["static_rate_bytes_s"] = json!(1);
        cfg["write_policy"]["write_burst_bytes"] = json!(8);
        cfg["write_policy"]["enforce_write_budget"] = json!(false);
        let (_engine, inner, _buf) = put_test_engine(cfg, Some(&kv_url), &s3_url, 1);
        for i in 0..4u8 {
            let comp = put::run_put_job(
                inner.clone(),
                make_put_job(&inner, vec![offload_key(10 + i)]),
            )
            .await;
            assert_eq!(comp.failures, vec![FAIL_OK]);
            assert_eq!(comp.bytes, 8);
        }
        assert_eq!(inner.metrics.write_budget_denied.load(Ordering::Relaxed), 0);
        assert_eq!(
            inner
                .metrics
                .write_budget_refunded_bytes
                .load(Ordering::Relaxed),
            0
        );
        assert_eq!(inner.stats_map().get("write_budget_enforced"), Some(&0.0));
        let claims = kv_seen
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.path.ends_with("/claim"))
            .count();
        assert_eq!(claims, 4);
    }

    #[test]
    fn presence_compaction_threshold_helper() {
        assert!(!should_compact_presence(0, 0, Duration::from_secs(3600)));
        assert!(!should_compact_presence(4095, 0, Duration::from_secs(1)));
        assert!(should_compact_presence(4096, 0, Duration::from_secs(1)));
        // max(4096, filter_keys/4): filter 400 -> threshold 4096 still.
        assert!(!should_compact_presence(4095, 400, Duration::from_secs(1)));
        // filter_keys/4 above 4096 raises the threshold.
        assert!(!should_compact_presence(
            20_000,
            80_004,
            Duration::from_secs(1)
        ));
        assert!(should_compact_presence(
            20_001,
            80_004,
            Duration::from_secs(1)
        ));
        assert!(!should_compact_presence(1, 0, Duration::from_secs(599)));
        assert!(should_compact_presence(1, 0, Duration::from_secs(600)));
    }

    #[tokio::test]
    async fn presence_compaction_applies_snapshot_and_prunes_deltas() {
        let ns_id = "ns-placeholder".to_string();
        let k1 = offload_key(21);
        let kid1 = key_id_string(&k1).unwrap();
        let filter = Fuse16::build(&[kid1.as_bytes().to_vec()]).unwrap();
        let snap = Snapshot {
            ns: ns_id.clone(),
            seq: 20,
            keys: 1,
            filter: Some(filter.to_snapshot()),
            built_at_ms: 0,
        };
        let bin = encode_snapshot_binary(&snap).unwrap();
        let bin_srv = bin.clone();
        let (kv_url, _seen) = spawn_http_server(move |req| {
            if req.method == "GET" && req.path.ends_with("/snapshot") {
                (200, bin_srv.clone())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let engine = make_engine();
        let inner = engine.inner.clone();
        inner.ready.store(true, Ordering::SeqCst);
        inner.control.lock().unwrap().seq = 10;
        {
            let mut p = inner.presence.write().unwrap();
            p.apply_snapshot(
                10,
                Some(Fuse16::build(&[kid1.as_bytes().to_vec()]).unwrap()),
                1,
            );
            for i in 0..5000u32 {
                p.apply_add(&format!("extra-{i}"), 11);
            }
        }
        assert!(!engine.maybe_present(&offload_key(22)));
        let kvcat = Arc::new(KvcatClient::new(&kv_url, None));
        let s3 = Arc::new(S3Store::new(
            vec!["http://127.0.0.1:9".into()],
            "kvcat-meta",
            "us-east-1",
            s3_creds(),
        ));
        let mut last = Instant::now();
        let compacted = maybe_compact_presence(&inner, &kvcat, &s3, &ns_id, "", &mut last).await;
        assert!(compacted);
        assert_eq!(inner.control.lock().unwrap().seq, 20);
        assert_eq!(inner.presence.read().unwrap().add_count(), 0);
        assert!(engine.maybe_present(&k1));
        assert!(!engine.maybe_present(&offload_key(22)));
        assert!(last.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn presence_compaction_failure_keeps_state_and_ready() {
        let (kv_bad, _seen) = spawn_http_server(|_| (500, b"{}".to_vec())).await;
        let engine = make_engine();
        let inner = engine.inner.clone();
        inner.ready.store(true, Ordering::SeqCst);
        inner.control.lock().unwrap().seq = 5;
        {
            let mut p = inner.presence.write().unwrap();
            p.apply_snapshot(5, Some(Fuse16::build(&[b"a".to_vec()]).unwrap()), 1);
            for i in 0..4500u32 {
                p.apply_add(&format!("f-{i}"), 6);
            }
        }
        let kvcat = Arc::new(KvcatClient::new(&kv_bad, None));
        let s3 = Arc::new(S3Store::new(
            vec!["http://127.0.0.1:9".into()],
            "kvcat-meta",
            "us-east-1",
            s3_creds(),
        ));
        let mut last = Instant::now() - Duration::from_secs(700);
        let compacted =
            maybe_compact_presence(&inner, &kvcat, &s3, "ns-placeholder", "", &mut last).await;
        assert!(!compacted);
        assert!(last.elapsed() >= Duration::from_secs(600));
        assert_eq!(inner.control.lock().unwrap().seq, 5);
        assert_eq!(inner.presence.read().unwrap().add_count(), 4500);
        assert!(inner.ready.load(Ordering::Relaxed));

        // A snapshot behind control.seq must not regress state.
        let ns_id = "ns-placeholder";
        let old_filter = Fuse16::build(&[b"old".to_vec()]).unwrap();
        let old_snap = Snapshot {
            ns: ns_id.to_string(),
            seq: 4,
            keys: 1,
            filter: Some(old_filter.to_snapshot()),
            built_at_ms: 0,
        };
        let old_bin = encode_snapshot_binary(&old_snap).unwrap();
        let (kv_old, _seen2) = spawn_http_server(move |req| {
            if req.path.ends_with("/snapshot") {
                (200, old_bin.clone())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let kvcat2 = Arc::new(KvcatClient::new(&kv_old, None));
        let mut last2 = Instant::now();
        let compacted2 = maybe_compact_presence(&inner, &kvcat2, &s3, ns_id, "", &mut last2).await;
        assert!(!compacted2);
        assert_eq!(inner.control.lock().unwrap().seq, 5);
        assert_eq!(inner.presence.read().unwrap().add_count(), 4500);
    }

    #[tokio::test]
    async fn advisory_claim_runs_concurrently_with_upload_and_publishes() {
        let claim_time = Arc::new(Mutex::new(None));
        let claim_time_srv = claim_time.clone();
        let (kv_url, _kv_seen) = spawn_full_http_server(move |req| {
            if req.path.ends_with("/claim") {
                *claim_time_srv.lock().unwrap() = Some(Instant::now());
                FullResp::new(200)
                    .body(br#"{"results":["granted"]}"#.to_vec())
                    .delay(Duration::from_millis(150))
            } else {
                FullResp::new(404).body(b"{}".to_vec())
            }
        })
        .await;
        let s3_time = Arc::new(Mutex::new(None));
        let s3_time_srv = s3_time.clone();
        let (s3_url, _s3_seen) = spawn_full_http_server(move |req| {
            if req.method == "PUT" {
                *s3_time_srv.lock().unwrap() = Some(Instant::now());
                FullResp::new(200)
            } else {
                FullResp::new(404).body(b"{}".to_vec())
            }
        })
        .await;
        let mut cfg = base_cfg();
        cfg["write_policy"]["claim_mode"] = json!("advisory");
        let (_engine, inner, _buf) = put_test_engine(cfg, Some(&kv_url), &s3_url, 1);
        let comp = tokio::time::timeout(
            Duration::from_secs(2),
            put::run_put_job(inner.clone(), make_put_job(&inner, vec![offload_key(41)])),
        )
        .await
        .unwrap();
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(comp.bytes, 8);
        assert_eq!(inner.control.lock().unwrap().pending_publishes.len(), 1);
        assert!(inner.control.lock().unwrap().pending_releases.is_empty());
        assert_eq!(inner.presence.read().unwrap().own_write_count(), 1);
        let ct = claim_time.lock().unwrap().unwrap();
        let st = s3_time.lock().unwrap().unwrap();
        assert!(
            st < ct + Duration::from_millis(120),
            "upload waited for claim: claim={ct:?}, s3={st:?}"
        );
    }

    #[tokio::test]
    async fn advisory_claim_failure_aborts_uploads_and_releases() {
        let (kv_url, kv_seen) = spawn_http_server(|req| {
            if req.path.ends_with("/claim/release") {
                (200, br#"{"released":2}"#.to_vec())
            } else if req.path.ends_with("/claim") {
                (500, b"{}".to_vec())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let (s3_url, s3_seen) = spawn_http_server(|req| {
            if req.method == "PUT" {
                (200, Vec::new())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let mut cfg = base_cfg();
        cfg["write_policy"]["claim_mode"] = json!("advisory");
        cfg["write_policy"]["static_rate_bytes_s"] = json!(1);
        cfg["write_policy"]["write_burst_bytes"] = json!(10_000);
        let (_engine, inner, _buf) = put_test_engine(cfg.clone(), Some(&kv_url), &s3_url, 2);
        let keys = vec![offload_key(51), offload_key(52)];
        let kids: Vec<String> = keys.iter().map(|k| key_id_string(k).unwrap()).collect();
        let comp = tokio::time::timeout(
            Duration::from_secs(2),
            put::run_put_job(inner.clone(), make_put_job(&inner, keys)),
        )
        .await
        .unwrap();
        assert_eq!(comp.failures, vec![FAIL_SKIPPED, FAIL_SKIPPED]);
        assert_eq!(comp.ok, vec![false, false]);
        assert_eq!(comp.bytes, 0);
        assert!(inner.control.lock().unwrap().pending_publishes.is_empty());
        assert_eq!(inner.control.lock().unwrap().pending_releases.len(), 2);
        assert_eq!(inner.presence.read().unwrap().own_write_count(), 0);
        assert_eq!(
            inner
                .metrics
                .write_budget_refunded_bytes
                .load(Ordering::Relaxed),
            16
        );
        // Uploads were attempted before claim reconciliation, then discarded.
        assert_eq!(
            s3_seen
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.method == "PUT")
                .count(),
            2
        );
        assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 2);
        assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 16);
        assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 16);
        assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 16);
        assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 2);
        assert!(flush_pending_publishes(&inner).await);
        assert!(inner.control.lock().unwrap().pending_releases.is_empty());
        {
            let seen = kv_seen.lock().unwrap();
            let rel: Vec<&ReqRecord> = seen
                .iter()
                .filter(|r| r.path.ends_with("/claim/release"))
                .collect();
            assert_eq!(rel.len(), 1);
            let body: Value = serde_json::from_slice(&rel[0].body).unwrap();
            let released: Vec<String> = body["keys"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect();
            assert_eq!(released, kids);
        }

        // Timeout path: hanging claim times out at job deadline -> abort.
        let hang = spawn_hanging_server().await;
        let (s3_url2, _s3_seen2) = spawn_http_server(|req| {
            if req.method == "PUT" {
                (200, Vec::new())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let (_engine2, inner2, _buf2) = put_test_engine(cfg, Some(&hang), &s3_url2, 1);
        let mut job = make_put_job(&inner2, vec![offload_key(53)]);
        job.deadline = Instant::now() + Duration::from_millis(180);
        let t0 = Instant::now();
        let comp2 = tokio::time::timeout(
            Duration::from_secs(2),
            put::run_put_job(inner2.clone(), job),
        )
        .await
        .unwrap();
        assert!(t0.elapsed() < Duration::from_millis(900));
        assert_eq!(comp2.failures, vec![FAIL_SKIPPED]);
        assert_eq!(comp2.bytes, 0);
        assert!(inner2.control.lock().unwrap().pending_publishes.is_empty());
        assert_eq!(inner2.control.lock().unwrap().pending_releases.len(), 1);
        assert_eq!(inner2.metrics.put_attempts.load(Ordering::Relaxed), 1);
        assert_eq!(inner2.metrics.put_attempt_bytes.load(Ordering::Relaxed), 8);
        assert_eq!(inner2.metrics.bytes_put.load(Ordering::Relaxed), 8);
        assert_eq!(inner2.metrics.put_orphan_bytes.load(Ordering::Relaxed), 8);
    }

    #[tokio::test]
    async fn advisory_claim_status_mapping_and_local_skip_release() {
        let (kv_url, _kv_seen) = spawn_http_server(|req| {
            if req.path.ends_with("/claim") {
                (
                    200,
                    br#"{"results":["granted","exists","busy","granted"]}"#.to_vec(),
                )
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let (s3_url, s3_seen) = spawn_http_server(|req| {
            if req.method == "PUT" {
                (200, Vec::new())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let mut cfg = base_cfg();
        cfg["write_policy"]["claim_mode"] = json!("advisory");
        let (_engine, inner, _buf) = put_test_engine(cfg, Some(&kv_url), &s3_url, 4);
        let keys = vec![
            offload_key(61),
            offload_key(62),
            offload_key(63),
            offload_key(64),
        ];
        let kids: Vec<String> = keys.iter().map(|k| key_id_string(k).unwrap()).collect();
        // k1 is locally present, so it is skipped (not uploaded) yet the claim
        // returns Granted, which must be released.
        inner.presence.write().unwrap().apply_add_raw(&keys[0], 1);
        let comp = tokio::time::timeout(
            Duration::from_secs(2),
            put::run_put_job(inner.clone(), make_put_job(&inner, keys)),
        )
        .await
        .unwrap();
        assert_eq!(
            comp.failures,
            vec![FAIL_SKIPPED, FAIL_SKIPPED, FAIL_SKIPPED, FAIL_OK]
        );
        assert_eq!(comp.ok, vec![true, true, false, true]);
        assert_eq!(comp.bytes, 8);
        assert_eq!(
            s3_seen
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.method == "PUT")
                .count(),
            3
        );
        {
            let ctrl = inner.control.lock().unwrap();
            assert_eq!(ctrl.pending_publishes.len(), 1);
            assert_eq!(ctrl.pending_publishes[0].1.key, kids[3]);
            assert_eq!(ctrl.pending_releases.len(), 1);
            assert_eq!(ctrl.pending_releases[0].1, kids[0]);
        }
        assert_eq!(inner.presence.read().unwrap().own_write_count(), 1);
        // Uploaded Exists/Busy keys are discarded and counted as orphans.
        assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 3);
        assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 24);
        assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 24);
        assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 16);
        assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 3);
        // 32 B reserved, 8 B consumed -> 24 B refunded.
        assert_eq!(
            inner
                .metrics
                .write_budget_refunded_bytes
                .load(Ordering::Relaxed),
            24
        );
    }

    #[tokio::test]
    async fn advisory_claim_failure_with_allow_unclaimed_publishes_uploads() {
        let (kv_url, _kv_seen) = spawn_http_server(|req| {
            if req.path.ends_with("/claim") {
                (500, b"{}".to_vec())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let (s3_url, _s3_seen) = spawn_http_server(|req| {
            if req.method == "PUT" {
                (200, Vec::new())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let mut cfg = base_cfg();
        cfg["write_policy"]["claim_mode"] = json!("advisory");
        cfg["write_policy"]["allow_unclaimed_writes"] = json!(true);
        let (_engine, inner, _buf) = put_test_engine(cfg, Some(&kv_url), &s3_url, 2);
        let keys = vec![offload_key(71), offload_key(72)];
        let comp = tokio::time::timeout(
            Duration::from_secs(2),
            put::run_put_job(inner.clone(), make_put_job(&inner, keys)),
        )
        .await
        .unwrap();
        assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
        assert_eq!(comp.ok, vec![true, true]);
        assert_eq!(comp.bytes, 16);
        assert_eq!(inner.control.lock().unwrap().pending_publishes.len(), 2);
        assert!(inner.control.lock().unwrap().pending_releases.is_empty());
        assert_eq!(inner.presence.read().unwrap().own_write_count(), 2);
    }

    #[test]
    fn publish_queue_merge_keeps_latest_duplicate_and_capacity_semantics() {
        let engine = make_engine();
        let inner = engine.inner.clone();
        let mk = |key: &str, len: u32| ObjMeta {
            key: key.into(),
            len,
            pos: 0,
            parent: "-".into(),
            class: "auto".into(),
            xxh3: "00".into(),
            durability: String::new(),
            seg: String::new(),
            seg_off: 0,
            mac: String::new(),
        };
        let ns = inner.current_ns_id();
        inner.enqueue_publishes(&ns, vec![mk("k1", 8), mk("k1", 16)]);
        {
            let c = inner.control.lock().unwrap();
            assert_eq!(c.pending_publishes.len(), 1);
            assert_eq!(c.pending_publishes[0].1.len, 16);
        }
        inner.enqueue_publishes(&ns, vec![mk("k1", 24), mk("k2", 8)]);
        {
            let c = inner.control.lock().unwrap();
            assert_eq!(c.pending_publishes.len(), 2);
            let k1 = c
                .pending_publishes
                .iter()
                .find(|(_, o)| o.key == "k1")
                .unwrap();
            assert_eq!(k1.1.len, 24);
        }
        // Same key under a different ns is a distinct entry.
        inner.enqueue_publishes("other-ns", vec![mk("k1", 32)]);
        assert_eq!(inner.control.lock().unwrap().pending_publishes.len(), 3);
        // Flush-side dedupe keeps the later queue entry per (ns, key).
        let deduped = dedupe_publish_queue(vec![
            (ns.clone(), mk("a", 1)),
            ("other-ns".into(), mk("a", 2)),
            (ns.clone(), mk("a", 3)),
        ]);
        assert_eq!(deduped.len(), 2);
        assert_eq!(deduped[0].1.len, 3);
        assert_eq!(deduped[1].1.len, 2);
        // Older requeue keeps the newer existing entry; newer incoming wins.
        let mut q = vec![(ns.clone(), mk("x", 99))];
        assert_eq!(
            merge_publish_into(&mut q, vec![(ns.clone(), mk("x", 1))], false),
            0
        );
        assert_eq!(q[0].1.len, 99);
        assert_eq!(
            merge_publish_into(&mut q, vec![(ns.clone(), mk("x", 5))], true),
            0
        );
        assert_eq!(q[0].1.len, 5);
    }

    #[tokio::test]
    async fn publish_batch_limits_count_bytes_and_keeps_order() {
        let mk = |key: String| ObjMeta {
            key,
            len: 8,
            pos: 0,
            parent: "-".into(),
            class: "auto".into(),
            xxh3: "00".into(),
            durability: String::new(),
            seg: String::new(),
            seg_off: 0,
            mac: String::new(),
        };
        let ns = "ns-b";
        let orig: Vec<(String, ObjMeta)> = (0..600)
            .map(|i| (ns.to_string(), mk(format!("k{i}"))))
            .collect();
        let (matched, keep, stale) = select_publish_batch(orig, ns);
        assert_eq!(matched.len(), 500);
        assert_eq!(matched[0].key, "k0");
        assert_eq!(matched[499].key, "k499");
        assert_eq!(keep.len(), 100);
        assert_eq!(keep[0].1.key, "k500");
        assert_eq!(keep[99].1.key, "k599");
        assert_eq!(stale, 0);
        // ~1MiB byte cap: ~300071 B entries -> 3 fit, 4th stays in order.
        let big: Vec<(String, ObjMeta)> = (0..4u32)
            .map(|i| {
                let mut k = i.to_string();
                k.push_str(&"q".repeat(300_000 - k.len()));
                (ns.to_string(), mk(k))
            })
            .collect();
        let (matched_b, keep_b, _) = select_publish_batch(big, ns);
        assert_eq!(matched_b.len(), 3);
        assert_eq!(keep_b.len(), 1);
        // At least one entry is always selected even if it exceeds the cap.
        let huge = vec![
            (ns.to_string(), mk("z".repeat(1_200_000))),
            (ns.to_string(), mk("small".to_string())),
        ];
        let (matched_h, keep_h, _) = select_publish_batch(huge, ns);
        assert_eq!(matched_h.len(), 1);
        assert_eq!(keep_h.len(), 1);
        assert_eq!(keep_h[0].1.key, "small");
        // Stale-ns entries dropped and reported separately.
        let mixed = vec![
            ("old".to_string(), mk("old1".to_string())),
            (ns.to_string(), mk("cur".to_string())),
            ("old".to_string(), mk("old2".to_string())),
        ];
        let (matched_m, keep_m, stale_m) = select_publish_batch(mixed, ns);
        assert_eq!(matched_m.len(), 1);
        assert!(keep_m.is_empty());
        assert_eq!(stale_m, 2);

        // Integration: flush sends 500 then the remaining 100.
        let (kv_url, kv_seen) = spawn_http_server(|req| {
            if req.path.ends_with("/publish") {
                (200, br#"{"published":500,"skipped":0}"#.to_vec())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let engine = make_engine();
        let inner = engine.inner.clone();
        inner.control.lock().unwrap().kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
        let ns_now = inner.current_ns_id();
        let objs: Vec<ObjMeta> = (0..600).map(|i| mk(format!("j{i}"))).collect();
        inner.enqueue_publishes(&ns_now, objs);
        assert!(flush_pending_publishes(&inner).await);
        assert_eq!(inner.control.lock().unwrap().pending_publishes.len(), 100);
        assert!(flush_pending_publishes(&inner).await);
        assert!(inner.control.lock().unwrap().pending_publishes.is_empty());
        let seen = kv_seen.lock().unwrap();
        let pubs: Vec<&ReqRecord> = seen
            .iter()
            .filter(|r| r.path.ends_with("/publish"))
            .collect();
        assert_eq!(pubs.len(), 2);
        let req1: PublishRequest = serde_json::from_slice(&pubs[0].body).unwrap();
        let req2: PublishRequest = serde_json::from_slice(&pubs[1].body).unwrap();
        assert_eq!(req1.objs.len(), 500);
        assert_eq!(req2.objs.len(), 100);
    }

    #[tokio::test]
    async fn publish_failure_retries_unlimited_and_recovers_with_backoff_helper() {
        assert_eq!(next_publish_backoff_ms(0), 500);
        assert_eq!(next_publish_backoff_ms(500), 1000);
        assert_eq!(next_publish_backoff_ms(1000), 2000);
        assert_eq!(next_publish_backoff_ms(16_000), 30_000);
        assert_eq!(next_publish_backoff_ms(30_000), 30_000);
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_srv = calls.clone();
        let (kv_url, _seen) = spawn_http_server(move |req| {
            if req.path.ends_with("/publish") {
                let n = calls_srv.fetch_add(1, Ordering::SeqCst) + 1;
                if n <= 5 {
                    (500, b"{}".to_vec())
                } else {
                    (200, br#"{"published":1,"skipped":0}"#.to_vec())
                }
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let engine = make_engine();
        let inner = engine.inner.clone();
        inner.control.lock().unwrap().kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
        let ns_now = inner.current_ns_id();
        let obj = ObjMeta {
            key: "retry-k".into(),
            len: 8,
            pos: 0,
            parent: "-".into(),
            class: "auto".into(),
            xxh3: "00".into(),
            durability: String::new(),
            seg: String::new(),
            seg_off: 0,
            mac: String::new(),
        };
        inner.enqueue_publishes(&ns_now, vec![obj]);
        for _ in 0..5 {
            assert!(!flush_pending_publishes(&inner).await);
            assert_eq!(inner.control.lock().unwrap().pending_publishes.len(), 1);
            assert_eq!(inner.metrics.dropped_publishes.load(Ordering::Relaxed), 0);
        }
        assert!(flush_pending_publishes(&inner).await);
        assert!(inner.control.lock().unwrap().pending_publishes.is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 6);
        assert_eq!(inner.metrics.dropped_publishes.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn publish_drops_classified_stale_ns_and_queue_full() {
        let mk = |key: String| ObjMeta {
            key,
            len: 8,
            pos: 0,
            parent: "-".into(),
            class: "auto".into(),
            xxh3: "00".into(),
            durability: String::new(),
            seg: String::new(),
            seg_off: 0,
            mac: String::new(),
        };
        let engine = make_engine();
        let inner = engine.inner.clone();
        let ns_now = inner.current_ns_id();
        let objs: Vec<ObjMeta> = (0..(PENDING_PUBLISHES_CAP + 3))
            .map(|i| mk(format!("f{i}")))
            .collect();
        inner.enqueue_publishes(&ns_now, objs);
        assert_eq!(
            inner.control.lock().unwrap().pending_publishes.len(),
            PENDING_PUBLISHES_CAP
        );
        assert_eq!(inner.metrics.dropped_publishes.load(Ordering::Relaxed), 3);
        assert_eq!(
            inner
                .metrics
                .dropped_publishes_queue_full
                .load(Ordering::Relaxed),
            3
        );
        assert_eq!(
            inner
                .metrics
                .dropped_publishes_stale_ns
                .load(Ordering::Relaxed),
            0
        );
        // Dropped queue-full publishes count their logical lengths as orphans.
        assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 24);
        // Replacing an existing key at capacity does not drop.
        inner.enqueue_publishes(&ns_now, vec![mk("f0".to_string())]);
        assert_eq!(inner.metrics.dropped_publishes.load(Ordering::Relaxed), 3);
        assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 24);

        let engine2 = make_engine();
        let inner2 = engine2.inner.clone();
        inner2.enqueue_publishes("stale-ns", vec![mk("s1".to_string()), mk("s2".to_string())]);
        assert!(flush_pending_publishes(&inner2).await);
        assert!(inner2.control.lock().unwrap().pending_publishes.is_empty());
        assert_eq!(inner2.metrics.dropped_publishes.load(Ordering::Relaxed), 2);
        assert_eq!(
            inner2
                .metrics
                .dropped_publishes_stale_ns
                .load(Ordering::Relaxed),
            2
        );
        assert_eq!(
            inner2
                .metrics
                .dropped_publishes_queue_full
                .load(Ordering::Relaxed),
            0
        );
        assert_eq!(inner2.metrics.put_orphan_bytes.load(Ordering::Relaxed), 16);
        let stats = inner2.stats_map();
        assert_eq!(stats.get("dropped_publishes_stale_ns"), Some(&2.0));
        assert_eq!(stats.get("dropped_publishes_queue_full"), Some(&0.0));
        assert_eq!(stats.get("put_orphan_bytes"), Some(&16.0));
    }

    fn cfg_with_rdma_adaptive(threshold: u32, cooldown_ms: u64, adaptive: bool) -> Value {
        let mut cfg = cfg_with_rdma(1000, 100);
        cfg["rdma"]["adaptive_fallback"] = json!(adaptive);
        cfg["rdma"]["decline_threshold"] = json!(threshold);
        cfg["rdma"]["fallback_cooldown_ms"] = json!(cooldown_ms);
        cfg
    }

    fn ensure_python() {
        static INIT: OnceLock<()> = OnceLock::new();
        INIT.get_or_init(pyo3::prepare_freethreaded_python);
    }

    fn prefetch_test_body(i: u8) -> Vec<u8> {
        (0..8)
            .map(|j| i.wrapping_mul(17).wrapping_add(j as u8))
            .collect()
    }

    async fn wait_prefetch_ready(inner: &Arc<EngineInner>, key: &[u8], timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let ready = {
                let c = inner.prefetch.lock().unwrap();
                matches!(
                    c.entries.get(key).map(|e| &e.state),
                    Some(PrefetchState::Ready { .. })
                )
            };
            if ready {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn wait_prefetch_absent(inner: &Arc<EngineInner>, key: &[u8], timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            let absent = {
                let c = inner.prefetch.lock().unwrap();
                !c.entries.contains_key(key)
            };
            if absent {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn prefetch_hits_serve_get_without_second_s3_request() {
        ensure_python();
        let b0 = prefetch_test_body(1);
        let b1 = prefetch_test_body(2);
        let k0 = offload_key(40);
        let k1 = offload_key(41);
        let (kb, ko) = pack_keys(vec![k0.clone(), k1.clone()]);
        let (pb, po) = pack_keys(vec![Vec::new(), k0.clone()]);
        let engine = make_engine();
        let inner = engine.inner.clone();
        inner.ready.store(true, Ordering::SeqCst);
        *inner.rt_handle.lock().unwrap() = Some(tokio::runtime::Handle::current());
        let ns_id = inner.current_ns_id();
        let kid0 = key_id_string(&k0).unwrap();
        let kid1 = key_id_string(&k1).unwrap();
        let obj0 = kvs3_common::key::object_key_from_offload(&ns_id, &k0).unwrap();
        let obj1 = kvs3_common::key::object_key_from_offload(&ns_id, &k1).unwrap();
        let xxh0 = kvs3_common::xxh3::xxh3_hex(&b0);
        let xxh1 = kvs3_common::xxh3::xxh3_hex(&b1);
        let entries = vec![
            (
                obj0.clone(),
                kid0.clone(),
                "-".to_string(),
                b0.clone(),
                xxh0,
            ),
            (obj1.clone(), kid1.clone(), kid0.clone(), b1.clone(), xxh1),
        ];
        let ns_srv = ns_id.clone();
        let (url, seen) = spawn_full_http_server(move |req| {
            for (obj, kid, parent, body, xxh) in &entries {
                if req.path.contains(obj.as_str()) {
                    return FullResp::new(200)
                        .header("Content-Length", body.len().to_string())
                        .header("x-amz-meta-kv-ns", ns_srv.clone())
                        .header("x-amz-meta-kv-key", kid.clone())
                        .header("x-amz-meta-kv-parent", parent.clone())
                        .header("x-amz-meta-kv-xxh3", xxh.clone())
                        .body(body.clone());
                }
            }
            FullResp::new(404).header("Content-Length", "0")
        })
        .await;
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![url],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        let mut buf = vec![0u8; 16];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 2, 8) });
        *inner.slot_region.write().unwrap() = Some(region);

        // Submit twice: duplicate keys are skipped without extra S3 GETs.
        Python::with_gil(|py| {
            let kbpy = PyBytes::new(py, &kb);
            let pbpy = PyBytes::new(py, &pb);
            engine
                .submit_prefetch("req-w8".into(), &kbpy, ko.clone(), &pbpy, po.clone())
                .unwrap();
            engine
                .submit_prefetch("req-w8".into(), &kbpy, ko.clone(), &pbpy, po.clone())
                .unwrap();
        });
        assert!(wait_prefetch_ready(&inner, &k0, Duration::from_secs(2)).await);
        assert!(wait_prefetch_ready(&inner, &k1, Duration::from_secs(2)).await);
        assert_eq!(seen.lock().unwrap().len(), 2);
        assert_eq!(inner.metrics.prefetch_requests.load(Ordering::Relaxed), 4);
        assert_eq!(inner.metrics.prefetch_drops.load(Ordering::Relaxed), 0);

        // submit_get via the FFI queue path, then run the queued job.
        engine
            .submit_get(
                5,
                vec![0, 1],
                vec![k0.clone(), k1.clone()],
                vec![4, 8],
                vec![Vec::new(), k0.clone()],
                0,
                5.0,
            )
            .unwrap();
        let job = {
            let mut q = inner.queue.lock().unwrap();
            q.reads.remove(0)
        };
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
        assert_eq!(comp.ok, vec![true, true]);
        assert_eq!(comp.bytes, 16);
        assert_eq!(comp.release_token, 0);
        assert_eq!(&buf[0..8], &b0[..]);
        assert_eq!(&buf[8..16], &b1[..]);
        // No normal S3 GET was issued after the two prefetch requests.
        assert_eq!(seen.lock().unwrap().len(), 2);
        assert_eq!(inner.metrics.prefetch_hits.load(Ordering::Relaxed), 2);
        assert_eq!(inner.metrics.prefetch_drops.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.bytes_get.load(Ordering::Relaxed), 16);
        // Cache hit copies into the slot, so it is not counted as zero-copy.
        assert_eq!(inner.metrics.zero_copy_objects.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.zero_copy_bytes.load(Ordering::Relaxed), 0);
        assert_eq!(inner.control.lock().unwrap().report_buf.access.len(), 2);
        assert!(inner.prefetch.lock().unwrap().entries.is_empty());
        let stats = inner.stats_map();
        assert_eq!(stats.get("prefetch_requests"), Some(&4.0));
        assert_eq!(stats.get("prefetch_hits"), Some(&2.0));
        assert_eq!(stats.get("prefetch_drops"), Some(&0.0));
    }

    #[tokio::test]
    async fn prefetch_failures_are_not_cached_and_normal_get_succeeds() {
        ensure_python();
        for case in 0..3u8 {
            let body = prefetch_test_body(60 + case);
            let k = offload_key(60 + case);
            let kid = key_id_string(&k).unwrap();
            let engine = make_engine();
            let inner = engine.inner.clone();
            inner.ready.store(true, Ordering::SeqCst);
            *inner.rt_handle.lock().unwrap() = Some(tokio::runtime::Handle::current());
            let ns_id = inner.current_ns_id();
            let obj_key = kvs3_common::key::object_key_from_offload(&ns_id, &k).unwrap();
            let calls = Arc::new(AtomicUsize::new(0));
            let calls_srv = calls.clone();
            let body_srv = body.clone();
            let ns_srv = ns_id.clone();
            let kid_srv = kid.clone();
            let obj_srv = obj_key.clone();
            let (url, seen) = spawn_full_http_server(move |req| {
                if !req.path.contains(obj_srv.as_str()) {
                    return FullResp::new(404).header("Content-Length", "0");
                }
                let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
                let n = calls_srv.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    match case {
                        0 => {
                            let mut bad = body_srv.clone();
                            bad[0] ^= 0xFF;
                            FullResp::new(200)
                                .header("Content-Length", bad.len().to_string())
                                .header("x-amz-meta-kv-ns", ns_srv.clone())
                                .header("x-amz-meta-kv-key", kid_srv.clone())
                                .header("x-amz-meta-kv-parent", "-")
                                .header("x-amz-meta-kv-xxh3", xxh)
                                .body(bad)
                        }
                        1 => {
                            let bad = vec![0u8; body_srv.len() - 1];
                            FullResp::new(200)
                                .header("Content-Length", bad.len().to_string())
                                .header("x-amz-meta-kv-ns", ns_srv.clone())
                                .header("x-amz-meta-kv-key", kid_srv.clone())
                                .header("x-amz-meta-kv-parent", "-")
                                .header("x-amz-meta-kv-xxh3", xxh)
                                .body(bad)
                        }
                        _ => FullResp::new(200)
                            .header("Content-Length", body_srv.len().to_string())
                            .header("x-amz-meta-kv-ns", ns_srv.clone())
                            .header("x-amz-meta-kv-key", kid_srv.clone())
                            .header("x-amz-meta-kv-parent", "wrong-parent")
                            .header("x-amz-meta-kv-xxh3", xxh)
                            .body(body_srv.clone()),
                    }
                } else {
                    FullResp::new(200)
                        .header("Content-Length", body_srv.len().to_string())
                        .header("x-amz-meta-kv-ns", ns_srv.clone())
                        .header("x-amz-meta-kv-key", kid_srv.clone())
                        .header("x-amz-meta-kv-parent", "-")
                        .header("x-amz-meta-kv-xxh3", xxh)
                        .body(body_srv.clone())
                }
            })
            .await;
            inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
                vec![url],
                "kv-test-bucket",
                "us-east-1",
                s3_creds(),
            )));
            let mut buf = vec![0u8; 8];
            let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
            *inner.slot_region.write().unwrap() = Some(region);
            let (kb, ko) = pack_keys(vec![k.clone()]);
            let (pb, po) = pack_keys(vec![Vec::new()]);
            Python::with_gil(|py| {
                let kbpy = PyBytes::new(py, &kb);
                let pbpy = PyBytes::new(py, &pb);
                engine
                    .submit_prefetch("req-bad".into(), &kbpy, ko.clone(), &pbpy, po.clone())
                    .unwrap();
            });
            assert!(wait_prefetch_absent(&inner, &k, Duration::from_secs(2)).await);
            // Give the task a moment to account its drop and ensure it stays
            // absent (no failure marking/ready promotion).
            tokio::time::sleep(Duration::from_millis(10)).await;
            assert!(wait_prefetch_absent(&inner, &k, Duration::from_millis(50)).await);
            assert_eq!(inner.metrics.prefetch_drops.load(Ordering::Relaxed), 1);
            assert_eq!(inner.metrics.prefetch_hits.load(Ordering::Relaxed), 0);
            // Prefetch failure must not mark absent/cooldown/corrupt or poison
            // the breaker; a normal GET still fetches the valid body.
            {
                let now = mono_now_ms();
                let p = inner.presence.read().unwrap();
                assert!(!p.is_absent(&kid, now));
                assert!(!p.in_cooldown(&kid, now));
            }
            {
                let ctrl = inner.control.lock().unwrap();
                assert!(ctrl.report_buf.corrupt.is_empty());
                assert!(ctrl.report_buf.absent.is_empty());
            }
            let now_s = mono_now_ms() as f64 / 1000.0;
            assert_eq!(inner.breaker.lock().unwrap().window_counts(now_s).1, 0);
            let job = make_get_job(&inner, vec![k.clone()]);
            let comp = get::run_get_job(inner.clone(), job).await;
            assert_eq!(comp.failures, vec![FAIL_OK], "case {case}");
            assert_eq!(comp.release_token, 0);
            assert_eq!(&buf[..8], &body[..], "case {case}");
            assert_eq!(seen.lock().unwrap().len(), 2, "case {case}");
            assert_eq!(inner.metrics.prefetch_hits.load(Ordering::Relaxed), 0);
            assert_eq!(inner.metrics.zero_copy_objects.load(Ordering::Relaxed), 1);
            assert_eq!(inner.metrics.bytes_get.load(Ordering::Relaxed), 8);
        }
    }

    #[test]
    fn prefetch_cache_ttl_capacity_and_ns_rules() {
        let now = Instant::now();
        let mut c = PrefetchCache::new(8);
        // Expired entries are purged on query/insertion paths.
        c.entries.insert(
            b"old".to_vec(),
            PrefetchEntry {
                state: PrefetchState::InFlight,
                ns_id: "ns".into(),
                expires_at: now - Duration::from_secs(1),
                req_id: "r".into(),
                token: 99,
            },
        );
        assert_eq!(c.purge_expired(now), 1);
        assert!(c.entries.is_empty());
        // In-flight entries count against the row_bytes budget.
        c.insert_in_flight(b"a".to_vec(), "ns".into(), "r".into(), now, 1);
        assert_eq!(c.used_bytes(), 8);
        assert!(c.has_live_key(b"a", "ns", now));
        assert!(matches!(
            c.take_ready(b"a", "ns", now),
            PrefetchTake::InFlight
        ));
        // Wrong namespace is discarded.
        assert!(matches!(
            c.take_ready(b"a", "other", now),
            PrefetchTake::Discard
        ));
        assert!(c.entries.is_empty());
        // Wrong length Ready entry is discarded.
        c.entries.insert(
            b"b".to_vec(),
            PrefetchEntry {
                state: PrefetchState::Ready {
                    data: Arc::new(vec![0u8; 7]),
                },
                ns_id: "ns".into(),
                expires_at: now + PREFETCH_TTL,
                req_id: "r".into(),
                token: 2,
            },
        );
        assert!(matches!(
            c.take_ready(b"b", "ns", now),
            PrefetchTake::Discard
        ));
        assert!(c.entries.is_empty());
        // Valid Ready entry is returned once and removed.
        c.entries.insert(
            b"c".to_vec(),
            PrefetchEntry {
                state: PrefetchState::Ready {
                    data: Arc::new(vec![7u8; 8]),
                },
                ns_id: "ns".into(),
                expires_at: now + PREFETCH_TTL,
                req_id: "r".into(),
                token: 3,
            },
        );
        match c.take_ready(b"c", "ns", now) {
            PrefetchTake::Ready(d) => assert_eq!(*d, vec![7u8; 8]),
            _ => panic!("expected ready hit"),
        }
        assert!(c.entries.is_empty());

        // Entry-count cap evicts the earliest-expiring Ready entry.
        let mut cap = PrefetchCache::new(8);
        for i in 0..PREFETCH_MAX_ENTRIES {
            cap.entries.insert(
                format!("k{i:02}").into_bytes(),
                PrefetchEntry {
                    state: PrefetchState::Ready {
                        data: Arc::new(vec![i as u8; 8]),
                    },
                    ns_id: "ns".into(),
                    expires_at: now + Duration::from_millis(i as u64 + 1),
                    req_id: "r".into(),
                    token: i as u64,
                },
            );
        }
        assert_eq!(cap.entries.len(), PREFETCH_MAX_ENTRIES);
        assert!(cap.make_room(now));
        cap.insert_in_flight(b"new".to_vec(), "ns".into(), "r".into(), now, 1000);
        assert_eq!(cap.entries.len(), PREFETCH_MAX_ENTRIES);
        assert!(!cap.entries.contains_key(b"k00".as_slice()));
        assert!(cap.entries.contains_key(b"k63".as_slice()));
        assert!(cap.entries.contains_key(b"new".as_slice()));

        // Byte cap: in-flight reservations can make the next entry not fit;
        // in-flight entries are never evicted, so make_room skips instead.
        let big_row = PREFETCH_MAX_BYTES / 2 + 1;
        let mut big = PrefetchCache::new(big_row);
        assert!(big.make_room(now));
        big.insert_in_flight(b"x".to_vec(), "ns".into(), "r".into(), now, 1);
        assert_eq!(big.used_bytes(), big_row);
        assert!(!big.make_room(now));
        let mut too_big = PrefetchCache::new(PREFETCH_MAX_BYTES + 1);
        assert!(!too_big.make_room(now));
    }

    #[test]
    fn prefetch_ffi_validation_clear_and_close_invalidation() {
        ensure_python();
        let engine = make_engine();
        let inner = engine.inner.clone();
        let k0 = offload_key(70);
        let k1 = offload_key(71);
        let (kb, ko) = pack_keys(vec![k0.clone(), k1.clone()]);
        let (pb, po) = pack_keys(vec![Vec::new(), k0.clone()]);
        Python::with_gil(|py| {
            let kbpy = PyBytes::new(py, &kb);
            let pbpy = PyBytes::new(py, &pb);
            // Valid layout accepted; without a runtime handle keys are dropped
            // safely instead of blocking/panicking.
            engine
                .submit_prefetch("r0".into(), &kbpy, ko.clone(), &pbpy, po.clone())
                .unwrap();
            assert_eq!(inner.metrics.prefetch_requests.load(Ordering::Relaxed), 2);
            assert_eq!(inner.metrics.prefetch_drops.load(Ordering::Relaxed), 2);
            // Fewer parents than keys pads empty parents.
            let empty_pb = PyBytes::new(py, b"");
            engine
                .submit_prefetch("r0b".into(), &kbpy, ko.clone(), &empty_pb, vec![0u32])
                .unwrap();
            // Invalid packed layouts -> PyValueError.
            let err = engine
                .submit_prefetch(
                    "bad".into(),
                    &kbpy,
                    vec![1, kb.len() as u32],
                    &pbpy,
                    po.clone(),
                )
                .unwrap_err();
            assert!(err.is_instance_of::<pyo3::exceptions::PyValueError>(py));
            let err2 = engine
                .submit_prefetch("bad2".into(), &kbpy, vec![0], &pbpy, po.clone())
                .unwrap_err();
            assert!(err2.is_instance_of::<pyo3::exceptions::PyValueError>(py));
            let err3 = engine
                .submit_prefetch(
                    "bad3".into(),
                    &kbpy,
                    ko.clone(),
                    &pbpy,
                    vec![1, pb.len() as u32],
                )
                .unwrap_err();
            assert!(err3.is_instance_of::<pyo3::exceptions::PyValueError>(py));
            let (pb2, po2) = pack_keys(vec![Vec::new(), k0.clone(), k1.clone()]);
            let pb2py = PyBytes::new(py, &pb2);
            let err4 = engine
                .submit_prefetch("bad4".into(), &kbpy, ko.clone(), &pb2py, po2)
                .unwrap_err();
            assert!(err4.is_instance_of::<pyo3::exceptions::PyValueError>(py));
        });
        // clear_prefetch only removes entries tagged with that req_id.
        {
            let mut c = inner.prefetch.lock().unwrap();
            let now = Instant::now();
            for (key, req) in [(&k0, "r1"), (&k1, "r2")] {
                c.entries.insert(
                    key.clone(),
                    PrefetchEntry {
                        state: PrefetchState::Ready {
                            data: Arc::new(vec![1u8; 8]),
                        },
                        ns_id: inner.current_ns_id(),
                        expires_at: now + PREFETCH_TTL,
                        req_id: req.into(),
                        token: 1,
                    },
                );
            }
        }
        engine.clear_prefetch("r1".into());
        {
            let c = inner.prefetch.lock().unwrap();
            assert!(!c.entries.contains_key(&k0));
            assert!(c.entries.contains_key(&k1));
        }
        // Global invalidation (ns switch/drain/close helper) clears + bumps epoch.
        let epoch_before = inner.prefetch.lock().unwrap().epoch;
        inner.clear_prefetch_cache();
        {
            let c = inner.prefetch.lock().unwrap();
            assert!(c.entries.is_empty());
            assert_eq!(c.epoch, epoch_before + 1);
        }
    }

    #[test]
    fn prefetch_cleared_on_close() {
        ensure_python();
        let engine = make_engine();
        let inner = engine.inner.clone();
        let k = offload_key(72);
        {
            let mut c = inner.prefetch.lock().unwrap();
            c.entries.insert(
                k.clone(),
                PrefetchEntry {
                    state: PrefetchState::Ready {
                        data: Arc::new(vec![1u8; 8]),
                    },
                    ns_id: inner.current_ns_id(),
                    expires_at: Instant::now() + PREFETCH_TTL,
                    req_id: "r".into(),
                    token: 1,
                },
            );
        }
        Python::with_gil(|py| engine.close(py));
        assert!(inner.closed.load(Ordering::Relaxed));
        assert!(inner.prefetch.lock().unwrap().entries.is_empty());
    }

    #[tokio::test]
    async fn prefetch_wrong_ns_discard_and_inflight_clear() {
        ensure_python();
        // Wrong-namespace Ready entry is discarded and normal GET runs.
        let body = prefetch_test_body(73);
        let k = offload_key(73);
        let kid = key_id_string(&k).unwrap();
        let engine = make_engine();
        let inner = engine.inner.clone();
        inner.ready.store(true, Ordering::SeqCst);
        let ns_id = inner.current_ns_id();
        let obj_key = kvs3_common::key::object_key_from_offload(&ns_id, &k).unwrap();
        let body_srv = body.clone();
        let ns_srv = ns_id.clone();
        let kid_srv = kid.clone();
        let obj_srv = obj_key.clone();
        let (url, seen) = spawn_full_http_server(move |req| {
            if req.path.contains(obj_srv.as_str()) {
                let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
                FullResp::new(200)
                    .header("Content-Length", body_srv.len().to_string())
                    .header("x-amz-meta-kv-ns", ns_srv.clone())
                    .header("x-amz-meta-kv-key", kid_srv.clone())
                    .header("x-amz-meta-kv-parent", "-")
                    .header("x-amz-meta-kv-xxh3", xxh)
                    .body(body_srv.clone())
            } else {
                FullResp::new(404).header("Content-Length", "0")
            }
        })
        .await;
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![url],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        let mut buf = vec![0u8; 8];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        {
            let mut c = inner.prefetch.lock().unwrap();
            c.entries.insert(
                k.clone(),
                PrefetchEntry {
                    state: PrefetchState::Ready {
                        data: Arc::new(vec![0xEEu8; 8]),
                    },
                    ns_id: "stale-ns".into(),
                    expires_at: Instant::now() + PREFETCH_TTL,
                    req_id: "stale".into(),
                    token: 1,
                },
            );
        }
        let job = make_get_job(&inner, vec![k.clone()]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(&buf[..8], &body[..]);
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert_eq!(inner.metrics.prefetch_hits.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.prefetch_drops.load(Ordering::Relaxed), 1);
        assert!(inner.prefetch.lock().unwrap().entries.is_empty());

        // clear_prefetch removes in-flight entries; late results are discarded.
        *inner.rt_handle.lock().unwrap() = Some(tokio::runtime::Handle::current());
        let body2 = prefetch_test_body(74);
        let k2 = offload_key(74);
        let kid2 = key_id_string(&k2).unwrap();
        let ns2 = inner.current_ns_id();
        let obj2 = kvs3_common::key::object_key_from_offload(&ns2, &k2).unwrap();
        let body2_srv = body2.clone();
        let ns2_srv = ns2.clone();
        let obj2_srv = obj2.clone();
        let (url2, _seen2) = spawn_full_http_server(move |req| {
            if req.path.contains(obj2_srv.as_str()) {
                let xxh = kvs3_common::xxh3::xxh3_hex(&body2_srv);
                FullResp::new(200)
                    .header("Content-Length", body2_srv.len().to_string())
                    .header("x-amz-meta-kv-ns", ns2_srv.clone())
                    .header("x-amz-meta-kv-key", kid2.clone())
                    .header("x-amz-meta-kv-parent", "-")
                    .header("x-amz-meta-kv-xxh3", xxh)
                    .body(body2_srv.clone())
                    .delay(Duration::from_millis(20))
            } else {
                FullResp::new(404).header("Content-Length", "0")
            }
        })
        .await;
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![url2],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        let (kb, ko) = pack_keys(vec![k2.clone()]);
        let (pb, po) = pack_keys(vec![Vec::new()]);
        let drops_before = inner.metrics.prefetch_drops.load(Ordering::Relaxed);
        Python::with_gil(|py| {
            let kbpy = PyBytes::new(py, &kb);
            let pbpy = PyBytes::new(py, &pb);
            engine
                .submit_prefetch("req-clear".into(), &kbpy, ko.clone(), &pbpy, po.clone())
                .unwrap();
        });
        engine.clear_prefetch("req-clear".into());
        assert!(!inner.prefetch.lock().unwrap().entries.contains_key(&k2));
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(!inner.prefetch.lock().unwrap().entries.contains_key(&k2));
        assert!(inner.metrics.prefetch_drops.load(Ordering::Relaxed) > drops_before);
    }

    #[test]
    fn rdma_adaptive_state_machine_threshold_cooldown_and_half_open() {
        let engine = make_engine_v(cfg_with_rdma_adaptive(2, 30_000, true));
        let inner = engine.inner.clone();
        inner.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::new()));
        assert!(!inner.rdma_degraded());
        assert!(inner.get_rdma_transport().is_some());
        assert!(inner.rdma_put_enabled());
        assert_eq!(inner.metrics.rdma_degraded.load(Ordering::Relaxed), 0);
        // One failure is below threshold=2; success resets the counter.
        inner.note_rdma_failure();
        assert!(!inner.rdma_degraded());
        inner.note_rdma_success();
        inner.note_rdma_failure();
        assert!(!inner.rdma_degraded());
        inner.note_rdma_failure();
        assert!(inner.rdma_degraded());
        assert!(inner.get_rdma_transport().is_none());
        assert!(!inner.rdma_put_enabled());
        assert_eq!(inner.metrics.rdma_degraded.load(Ordering::Relaxed), 1);
        assert_eq!(inner.stats_map().get("rdma_degraded"), Some(&1.0));
        // Failures during an active cooldown keep it degraded.
        inner.note_rdma_failure();
        assert!(inner.rdma_degraded());
        // Cooldown elapsed -> half-open probe is allowed.
        inner.rdma_degrade.lock().unwrap().degraded_until_ms = mono_now_ms().saturating_sub(1);
        assert!(!inner.rdma_degraded());
        assert!(inner.get_rdma_transport().is_some());
        assert!(inner.rdma_put_enabled());
        // Half-open probe failure re-enters cooldown.
        inner.note_rdma_failure();
        assert!(inner.rdma_degraded());
        assert!(inner.get_rdma_transport().is_none());
        assert_eq!(inner.metrics.rdma_degraded.load(Ordering::Relaxed), 1);
        // Half-open probe success clears degradation and resets failures.
        inner.rdma_degrade.lock().unwrap().degraded_until_ms = mono_now_ms().saturating_sub(1);
        assert!(!inner.rdma_degraded());
        inner.note_rdma_success();
        assert!(!inner.rdma_degraded());
        assert_eq!(inner.metrics.rdma_degraded.load(Ordering::Relaxed), 0);
        assert_eq!(inner.stats_map().get("rdma_degraded"), Some(&0.0));
        inner.note_rdma_failure();
        assert!(!inner.rdma_degraded());

        // adaptive_fallback=false and threshold=0 disable degradation entirely.
        for (adaptive, threshold) in [(false, 5u32), (true, 0u32)] {
            let eng = make_engine_v(cfg_with_rdma_adaptive(threshold, 1000, adaptive));
            let inn = eng.inner.clone();
            inn.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::new()));
            for _ in 0..20 {
                inn.note_rdma_failure();
            }
            assert!(!inn.rdma_degraded());
            assert!(inn.get_rdma_transport().is_some());
            assert!(inn.rdma_put_enabled());
            assert_eq!(inn.metrics.rdma_degraded.load(Ordering::Relaxed), 0);
        }
        // cooldown=0 allows immediate half-open retries after threshold.
        let eng0 = make_engine_v(cfg_with_rdma_adaptive(1, 0, true));
        let inn0 = eng0.inner.clone();
        inn0.note_rdma_failure();
        assert_eq!(inn0.metrics.rdma_degraded.load(Ordering::Relaxed), 1);
        assert!(!inn0.rdma_degraded());
        inn0.note_rdma_success();
        assert_eq!(inn0.metrics.rdma_degraded.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn rdma_get_adaptive_degrade_skips_rdma_and_half_open_recovers() {
        let body: Vec<u8> = (0..8).map(|i| 0x90u8 + i as u8).collect();
        let engine = make_engine_v(cfg_with_rdma_adaptive(2, 60_000, true));
        let inner = engine.inner.clone();
        let k = offload_key(80);
        let kid = key_id_string(&k).unwrap();
        let ns_id = inner.current_ns_id();
        let mode = Arc::new(AtomicUsize::new(0));
        let mode_srv = mode.clone();
        let body_srv = body.clone();
        let ns_srv = ns_id.clone();
        let kid_srv = kid.clone();
        let (url, seen) = spawn_full_http_server(move |req| {
            if req.headers.contains_key("x-rustfs-nixl-buffer") {
                if mode_srv.load(Ordering::SeqCst) == 1 {
                    let buf_h = req.headers.get("x-rustfs-nixl-buffer").unwrap();
                    let (addr, len) = parse_rdma_buffer(buf_h);
                    assert_eq!(len, body_srv.len());
                    unsafe {
                        std::ptr::copy_nonoverlapping(body_srv.as_ptr(), addr as *mut u8, len);
                    }
                    let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
                    FullResp::new(200)
                        .header("Content-Length", "0")
                        .header("x-amz-rdma-reply", "200")
                        .header("x-amz-rdma-bytes-transferred", body_srv.len().to_string())
                        .header("x-amz-meta-kv-ns", ns_srv.clone())
                        .header("x-amz-meta-kv-key", kid_srv.clone())
                        .header("x-amz-meta-kv-parent", "-")
                        .header("x-amz-meta-kv-xxh3", xxh)
                } else {
                    FullResp::new(200)
                        .header("Content-Length", "0")
                        .header("x-amz-rdma-reply", "501")
                }
            } else {
                let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
                FullResp::new(200)
                    .header("Content-Length", body_srv.len().to_string())
                    .header("x-amz-meta-kv-ns", ns_srv.clone())
                    .header("x-amz-meta-kv-key", kid_srv.clone())
                    .header("x-amz-meta-kv-parent", "-")
                    .header("x-amz-meta-kv-xxh3", xxh)
                    .body(body_srv.clone())
            }
        })
        .await;
        inner.ready.store(true, Ordering::SeqCst);
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![url],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        let mut buf = vec![0u8; 8];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        inner.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::new()));
        for _ in 0..2 {
            let job = make_get_job(&inner, vec![k.clone()]);
            let comp = get::run_get_job(inner.clone(), job).await;
            assert_eq!(comp.failures, vec![FAIL_OK]);
        }
        assert_eq!(inner.metrics.rdma_declines.load(Ordering::Relaxed), 2);
        assert_eq!(inner.metrics.rdma_fallbacks.load(Ordering::Relaxed), 2);
        assert!(inner.rdma_degraded());
        assert!(inner.get_rdma_transport().is_none());
        assert!(!inner.rdma_put_enabled());
        assert_eq!(inner.metrics.rdma_degraded.load(Ordering::Relaxed), 1);
        {
            let recs = seen.lock().unwrap();
            let rdma_reqs = recs
                .iter()
                .filter(|r| r.headers.contains_key("x-rustfs-nixl-buffer"))
                .count();
            assert_eq!(rdma_reqs, 2);
        }
        // Degraded GET skips RDMA headers entirely.
        let job = make_get_job(&inner, vec![k.clone()]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        {
            let recs = seen.lock().unwrap();
            let rdma_reqs = recs
                .iter()
                .filter(|r| r.headers.contains_key("x-rustfs-nixl-buffer"))
                .count();
            assert_eq!(rdma_reqs, 2);
            assert_eq!(recs.len(), 5);
        }
        // Half-open probe succeeds over RDMA and clears degradation.
        inner.rdma_degrade.lock().unwrap().degraded_until_ms = mono_now_ms().saturating_sub(1);
        assert!(!inner.rdma_degraded());
        assert!(inner.get_rdma_transport().is_some());
        mode.store(1, Ordering::SeqCst);
        let job = make_get_job(&inner, vec![k.clone()]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(&buf[..8], &body[..]);
        assert_eq!(inner.metrics.rdma_get_objects.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.rdma_degraded.load(Ordering::Relaxed), 0);
        assert!(!inner.rdma_degraded());
        assert!(inner.get_rdma_transport().is_some());
        {
            let recs = seen.lock().unwrap();
            let rdma_reqs = recs
                .iter()
                .filter(|r| r.headers.contains_key("x-rustfs-nixl-buffer"))
                .count();
            assert_eq!(rdma_reqs, 3);
        }
        assert_eq!(inner.stats_map().get("rdma_degraded"), Some(&0.0));
    }

    #[tokio::test]
    async fn rdma_put_adaptive_degrade_skips_multipart_and_recovers_on_probe() {
        let pattern = put_pattern();
        let (url, seen, _parts) = spawn_mpu_s3(200, MockPart::Reply501, MockComplete::Ok).await;
        let mut cfg = base_cfg();
        cfg["rdma"] = json!({
            "mode": "rdma",
            "adaptive_fallback": true,
            "decline_threshold": 1,
            "fallback_cooldown_ms": 60_000,
            "transfer_timeout_ms": 1000,
            "release_margin_ms": 10
        });
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(
            cfg,
            url,
            1,
            &mut buf,
            Some(Arc::new(crate::rdma::SimulatedRdmaTransport::new())),
        );
        buf.copy_from_slice(&pattern);
        attach_granted_kvcat(&inner, 1).await;
        assert!(inner.rdma_put_enabled());
        let job = make_put_job(&inner, vec![offload_key(90)]);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(comp.release_token, 0);
        assert_eq!(inner.metrics.rdma_put_declines.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.rdma_put_fallbacks.load(Ordering::Relaxed), 1);
        assert!(inner.rdma_degraded());
        assert!(!inner.rdma_put_enabled());
        assert_eq!(inner.metrics.rdma_degraded.load(Ordering::Relaxed), 1);
        let first_reqs = seen.lock().unwrap().len();
        assert_eq!(first_reqs, 4);
        assert!(seen
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.method == "POST" && r.path.contains("uploads=")));
        // Next PUT skips RDMA multipart entirely and uses one plain HTTP PUT.
        attach_granted_kvcat(&inner, 1).await;
        let job2 = make_put_job(&inner, vec![offload_key(91)]);
        let comp2 = put::run_put_job(inner.clone(), job2).await;
        assert_eq!(comp2.failures, vec![FAIL_OK]);
        {
            let recs = seen.lock().unwrap();
            assert_eq!(recs.len(), first_reqs + 1);
            let last = recs.last().unwrap();
            assert_eq!(last.method, "PUT");
            assert!(!last.path.contains('?'));
            assert!(!last.headers.contains_key("x-rustfs-nixl-buffer"));
        }
        assert_eq!(inner.metrics.rdma_put_declines.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.rdma_put_fallbacks.load(Ordering::Relaxed), 1);
        // Half-open probe against a healthy RDMA multipart server succeeds.
        inner.rdma_degrade.lock().unwrap().degraded_until_ms = mono_now_ms().saturating_sub(1);
        assert!(inner.rdma_put_enabled());
        let (happy_url, happy_seen, _) =
            spawn_mpu_s3(200, MockPart::RdmaOk, MockComplete::Ok).await;
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![happy_url],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        attach_granted_kvcat(&inner, 1).await;
        let job3 = make_put_job(&inner, vec![offload_key(92)]);
        let comp3 = put::run_put_job(inner.clone(), job3).await;
        assert_eq!(comp3.failures, vec![FAIL_OK]);
        assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.rdma_degraded.load(Ordering::Relaxed), 0);
        assert!(!inner.rdma_degraded());
        assert!(inner.rdma_put_enabled());
        assert!(happy_seen
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.method == "POST" && r.path.contains("uploads=")));
    }

    #[tokio::test]
    async fn put_temp_durability_routes_http_to_temp_bucket_and_headers() {
        let pattern = put_pattern();
        let (s3_url, seen) = spawn_full_http_server(|req| {
            if req.method == "PUT" {
                FullResp::new(200)
            } else {
                FullResp::new(404).body(b"{}".to_vec())
            }
        })
        .await;
        let mut cfg = base_cfg();
        cfg["write_policy"]["durability"] = json!("temp");
        cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(cfg, s3_url, 1, &mut buf, None);
        buf.copy_from_slice(&pattern);
        attach_granted_kvcat(&inner, 1).await;
        let keys = vec![offload_key(101)];
        let kid = key_id_string(&keys[0]).unwrap();
        let job = make_put_job(&inner, keys);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(comp.bytes, 8);
        assert_eq!(
            inner.metrics.write_durability_temp.load(Ordering::Relaxed),
            1
        );
        assert_eq!(inner.stats_map().get("write_durability_temp"), Some(&1.0));
        {
            let ctrl = inner.control.lock().unwrap();
            assert_eq!(ctrl.pending_publishes.len(), 1);
            assert_eq!(ctrl.pending_publishes[0].1.key, kid);
            assert_eq!(ctrl.pending_publishes[0].1.durability, "temp");
        }
        let recs = seen.lock().unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].method, "PUT");
        assert!(recs[0].path.starts_with("/kv-temp-bucket/"));
        assert!(recs[0].path.contains(&kid));
        assert_eq!(
            recs[0]
                .headers
                .get("x-amz-meta-kv-durability")
                .map(String::as_str),
            Some("temp")
        );
        assert_eq!(recs[0].body, pattern);
    }

    #[tokio::test]
    async fn put_durable_default_stays_on_main_bucket_and_sends_header() {
        let pattern = put_pattern();
        let (s3_url, seen) = spawn_full_http_server(|req| {
            if req.method == "PUT" {
                FullResp::new(200)
            } else {
                FullResp::new(404).body(b"{}".to_vec())
            }
        })
        .await;
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(base_cfg(), s3_url, 1, &mut buf, None);
        buf.copy_from_slice(&pattern);
        attach_granted_kvcat(&inner, 1).await;
        let job = make_put_job_classes(&inner, vec![offload_key(102)], &["shared"]);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        // The default durability_by_class map contains temp entries, so the
        // compatibility gauge reflects that temp routing is configured.
        assert_eq!(
            inner.metrics.write_durability_temp.load(Ordering::Relaxed),
            1
        );
        assert_eq!(inner.stats_map().get("write_durability_temp"), Some(&1.0));
        assert_eq!(inner.metrics.put_durable_objects.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 0);
        {
            let ctrl = inner.control.lock().unwrap();
            assert_eq!(ctrl.pending_publishes.len(), 1);
            assert_eq!(ctrl.pending_publishes[0].1.durability, "durable");
        }
        let recs = seen.lock().unwrap();
        assert_eq!(recs.len(), 1);
        assert!(recs[0].path.starts_with("/kv-test-bucket/"));
        assert_eq!(
            recs[0]
                .headers
                .get("x-amz-meta-kv-durability")
                .map(String::as_str),
            Some("durable")
        );
    }

    #[tokio::test]
    async fn rdma_put_temp_durability_uses_temp_bucket_for_all_multipart_calls() {
        let pattern = put_pattern();
        let (url, seen, parts) = spawn_mpu_s3(200, MockPart::RdmaOk, MockComplete::Ok).await;
        let mut cfg = cfg_with_rdma(1000, 100);
        cfg["write_policy"]["durability"] = json!("temp");
        cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(
            cfg,
            url,
            1,
            &mut buf,
            Some(Arc::new(crate::rdma::SimulatedRdmaTransport::new())),
        );
        buf.copy_from_slice(&pattern);
        attach_granted_kvcat(&inner, 1).await;
        let keys = vec![offload_key(103)];
        let kid = key_id_string(&keys[0]).unwrap();
        let job = make_put_job(&inner, keys);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 1);
        assert_eq!(parts.lock().unwrap().len(), 1);
        {
            let ctrl = inner.control.lock().unwrap();
            assert_eq!(ctrl.pending_publishes.len(), 1);
            assert_eq!(ctrl.pending_publishes[0].1.key, kid);
            assert_eq!(ctrl.pending_publishes[0].1.durability, "temp");
        }
        let recs = seen.lock().unwrap();
        assert_eq!(recs.len(), 3);
        for rec in recs.iter() {
            assert!(
                rec.path.starts_with("/kv-temp-bucket/"),
                "path {}",
                rec.path
            );
        }
        assert_eq!(
            recs[0]
                .headers
                .get("x-amz-meta-kv-durability")
                .map(String::as_str),
            Some("temp")
        );
    }

    #[tokio::test]
    async fn get_main_404_falls_back_to_temp_bucket_and_verifies_headers() {
        let body: Vec<u8> = (0..8).map(|i| 0x50u8 + i as u8).collect();
        let engine = make_engine_v({
            let mut cfg = base_cfg();
            cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
            cfg
        });
        let inner = engine.inner.clone();
        let k = offload_key(111);
        let kid = key_id_string(&k).unwrap();
        let ns_id = inner.current_ns_id();
        let body_srv = body.clone();
        let kid_srv = kid.clone();
        let ns_srv = ns_id.clone();
        let (url, seen) = spawn_full_http_server(move |req| {
            if req.path.starts_with("/kv-test-bucket/") {
                FullResp::new(404).body(b"<Error><Code>NoSuchKey</Code></Error>".to_vec())
            } else if req.path.starts_with("/kv-temp-bucket/") {
                let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
                FullResp::new(200)
                    .header("x-amz-meta-kv-ns", ns_srv.clone())
                    .header("x-amz-meta-kv-key", kid_srv.clone())
                    .header("x-amz-meta-kv-parent", "-")
                    .header("x-amz-meta-kv-xxh3", xxh)
                    .body(body_srv.clone())
            } else {
                FullResp::new(500)
            }
        })
        .await;
        inner.ready.store(true, Ordering::SeqCst);
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![url],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        let mut buf = vec![0u8; 8];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        let job = make_get_job(&inner, vec![k]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(comp.bytes, 8);
        assert_eq!(&buf[..8], &body[..]);
        let recs = seen.lock().unwrap();
        assert_eq!(recs.len(), 2);
        assert!(recs[0].path.starts_with("/kv-test-bucket/"));
        assert!(recs[1].path.starts_with("/kv-temp-bucket/"));
        assert_eq!(recs[0].method, "GET");
        assert_eq!(recs[1].method, "GET");
    }

    #[tokio::test]
    async fn get_temp_fallback_404_is_not_found_and_nosuchbucket_not_retried() {
        // Both buckets return NoSuchKey -> FAIL_NOT_FOUND after two attempts.
        let engine = make_engine_v({
            let mut cfg = base_cfg();
            cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
            cfg
        });
        let inner = engine.inner.clone();
        let k = offload_key(112);
        let (url, seen) = spawn_full_http_server(|_req| {
            FullResp::new(404).body(b"<Error><Code>NoSuchKey</Code></Error>".to_vec())
        })
        .await;
        inner.ready.store(true, Ordering::SeqCst);
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![url],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        let mut buf = vec![0u8; 8];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        let job = make_get_job(&inner, vec![k]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_NOT_FOUND]);
        assert_eq!(seen.lock().unwrap().len(), 2);
        assert_eq!(inner.control.lock().unwrap().report_buf.absent.len(), 1);

        // NoSuchBucket on the main bucket is a config error and must not
        // fall back to the temp bucket.
        let engine2 = make_engine_v({
            let mut cfg = base_cfg();
            cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
            cfg
        });
        let inner2 = engine2.inner.clone();
        let k2 = offload_key(113);
        let (url2, seen2) = spawn_full_http_server(|_req| {
            FullResp::new(404).body(b"<Error><Code>NoSuchBucket</Code></Error>".to_vec())
        })
        .await;
        inner2.ready.store(true, Ordering::SeqCst);
        inner2.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![url2],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        let mut buf2 = vec![0u8; 8];
        let region2 = Arc::new(unsafe { SlotRegion::new(buf2.as_mut_ptr(), 1, 8) });
        *inner2.slot_region.write().unwrap() = Some(region2);
        let job2 = make_get_job(&inner2, vec![k2]);
        let comp2 = get::run_get_job(inner2.clone(), job2).await;
        assert_eq!(comp2.failures, vec![FAIL_CONFIG]);
        assert_eq!(seen2.lock().unwrap().len(), 1);
        assert_eq!(inner2.metrics.config_error_count(), 1);
    }

    #[tokio::test]
    async fn get_temp_fallback_reuses_rdma_headers_and_declines_fall_back() {
        let body: Vec<u8> = (0..8).map(|i| 0x30u8 + i as u8).collect();
        let mut cfg = base_cfg();
        cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
        cfg["rdma"] = json!({"mode": "get", "adaptive_fallback": false});
        let engine = make_engine_v(cfg);
        let inner = engine.inner.clone();
        let k = offload_key(114);
        let kid = key_id_string(&k).unwrap();
        let ns_id = inner.current_ns_id();
        let body_srv = body.clone();
        let kid_srv = kid.clone();
        let ns_srv = ns_id.clone();
        let (url, seen) = spawn_full_http_server(move |req| {
            if req.path.starts_with("/kv-test-bucket/") {
                FullResp::new(404).body(b"<Error><Code>NoSuchKey</Code></Error>".to_vec())
            } else {
                let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
                FullResp::new(200)
                    .header("x-amz-meta-kv-ns", ns_srv.clone())
                    .header("x-amz-meta-kv-key", kid_srv.clone())
                    .header("x-amz-meta-kv-parent", "-")
                    .header("x-amz-meta-kv-xxh3", xxh)
                    .body(body_srv.clone())
            }
        })
        .await;
        inner.ready.store(true, Ordering::SeqCst);
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![url],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        let mut buf = vec![0u8; 8];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        inner.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::new()));
        let job = make_get_job(&inner, vec![k]);
        let comp = get::run_get_job(inner.clone(), job).await;
        // The server serves ordinary HTTP (RDMA fallback), which the existing
        // GET path accepts while counting the fallback.
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(&buf[..8], &body[..]);
        let recs = seen.lock().unwrap();
        assert_eq!(recs.len(), 2);
        for rec in recs.iter() {
            assert!(rec.headers.contains_key("x-rustfs-nixl-buffer"));
        }
        assert_eq!(inner.metrics.rdma_fallbacks.load(Ordering::Relaxed), 1);
    }

    fn set_segment_io(mut cfg: Value, chunks: usize, max_bytes: u64, gap: u32) -> Value {
        cfg["io"]["segment_max_chunks"] = json!(chunks);
        cfg["io"]["segment_max_bytes"] = json!(max_bytes);
        cfg["io"]["segment_gap_max_rows"] = json!(gap);
        cfg
    }

    fn test_segment_key(ns: &str, key: &[u8], n: u32) -> String {
        kvs3_common::key::segment_object_key(
            ns,
            &key[..32],
            1_700_000_000_000,
            "0123456789abcdef",
            "job-5",
            n,
        )
        .unwrap()
    }

    fn segmap_body(entries: Vec<Value>) -> String {
        json!({"entries": entries}).to_string()
    }

    fn seg_entry(key: &str, seg: &str, off: u32, xxh3: &str, mac: &str, durability: &str) -> Value {
        json!({
            "key": key,
            "seg": seg,
            "seg_off": off,
            "xxh3": xxh3,
            "mac": mac,
            "durability": durability,
        })
    }

    async fn attach_segmap_kvcat(
        inner: &Arc<EngineInner>,
        status: u16,
        body: String,
        delay_ms: u64,
    ) -> Arc<AtomicUsize> {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits2 = hits.clone();
        let body = Arc::new(body);
        let (url, _seen) = spawn_full_http_server(move |req| {
            if req.path.contains("/segmap") {
                hits2.fetch_add(1, Ordering::SeqCst);
                let mut resp = FullResp::new(status).body(body.as_bytes().to_vec());
                if delay_ms > 0 {
                    resp = resp.delay(Duration::from_millis(delay_ms));
                }
                resp
            } else if req.path.contains("/claim") {
                FullResp::new(200).body(br#"{"results":["granted"]}"#.to_vec())
            } else {
                FullResp::new(404).body(b"{}".to_vec())
            }
        })
        .await;
        inner.control.lock().unwrap().kvcat = Some(Arc::new(KvcatClient::new(&url, None)));
        hits
    }

    #[derive(Clone, Copy)]
    enum SegS3Mode {
        Range,
        IgnoreRange,
        Status(u16),
        DelayRange(Duration),
    }

    fn parse_test_range(v: &str) -> Option<(usize, usize)> {
        let rest = v.trim().strip_prefix("bytes=")?;
        let (a, b) = rest.split_once('-')?;
        Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
    }

    async fn spawn_seg_s3(mode: SegS3Mode, object: Vec<u8>) -> (String, Arc<Mutex<Vec<FullReq>>>) {
        let object = Arc::new(object);
        spawn_full_http_server(move |req| {
            if let SegS3Mode::Status(st) = mode {
                return FullResp::new(st);
            }
            let obj: &[u8] = object.as_ref();
            let delay = match mode {
                SegS3Mode::DelayRange(d) => Some(d),
                _ => None,
            };
            let mut resp = if matches!(mode, SegS3Mode::IgnoreRange) {
                FullResp::new(200).body(obj.to_vec())
            } else if let Some(rh) = req.headers.get("range") {
                match parse_test_range(rh) {
                    Some((s, e)) if s <= e && e < obj.len() => FullResp::new(206)
                        .header("content-range", format!("bytes {s}-{e}/{}", obj.len()))
                        .body(obj[s..=e].to_vec()),
                    _ => {
                        FullResp::new(416).header("content-range", format!("bytes */{}", obj.len()))
                    }
                }
            } else {
                FullResp::new(200).body(obj.to_vec())
            };
            if let Some(d) = delay {
                resp = resp.delay(d);
            }
            resp
        })
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_segment_get(
        cfg: Value,
        keys: Vec<Vec<u8>>,
        entries: Vec<Value>,
        object: Vec<u8>,
        mode: SegS3Mode,
        kv_status: u16,
        kv_delay_ms: u64,
        deadline_ms: Option<u64>,
    ) -> (
        Vec<u8>,
        Vec<FullReq>,
        Arc<EngineInner>,
        CompletionData,
        Arc<AtomicUsize>,
    ) {
        let n = keys.len();
        let (url, seen) = spawn_seg_s3(mode, object).await;
        let mut buf = Vec::new();
        let (_engine, inner) = setup_get_engine(cfg, url, n, &mut buf);
        let hits = attach_segmap_kvcat(&inner, kv_status, segmap_body(entries), kv_delay_ms).await;
        let mut job = make_get_job(&inner, keys);
        if let Some(ms) = deadline_ms {
            job.deadline = Instant::now() + Duration::from_millis(ms);
        }
        let comp = get::run_get_job(inner.clone(), job).await;
        let recs = seen.lock().unwrap().clone();
        (buf, recs, inner, comp, hits)
    }

    async fn spawn_seg_put_server(
        fail_seg_status: Option<u16>,
        seg_delay_ms: u64,
    ) -> (String, Arc<Mutex<Vec<FullReq>>>) {
        spawn_full_http_server(move |req| {
            if req.method != "PUT" {
                return FullResp::new(404).body(b"{}".to_vec());
            }
            if req.path.contains("/seg/") {
                if let Some(st) = fail_seg_status {
                    return FullResp::new(st);
                }
                if seg_delay_ms > 0 {
                    return FullResp::new(200).delay(Duration::from_millis(seg_delay_ms));
                }
            }
            FullResp::new(200)
        })
        .await
    }

    #[test]
    fn put_segment_grouping_helper_boundaries() {
        let vals = vec![0usize, 1, 2, 3, 4];
        assert!(put::group_upload_indices(&[], 2, 100, 8).is_empty());
        assert_eq!(
            put::group_upload_indices(&vals, 2, 1000, 8),
            vec![vec![0, 1], vec![2, 3], vec![4]]
        );
        // max_bytes=16 with row_bytes=8 allows exactly 2 rows per group.
        assert_eq!(
            put::group_upload_indices(&vals, 8, 16, 8),
            vec![vec![0, 1], vec![2, 3], vec![4]]
        );
        // max_bytes=8 allows only single-row groups.
        assert_eq!(
            put::group_upload_indices(&vals, 8, 8, 8),
            vec![vec![0], vec![1], vec![2], vec![3], vec![4]]
        );
        assert_eq!(
            put::group_upload_indices(&[7, 2], 3, 16, 8),
            vec![vec![7, 2]]
        );
    }

    #[tokio::test]
    async fn put_segment_merges_two_keys_single_put_and_publishes_offsets() {
        let row0: Vec<u8> = (0..8).map(|i| 0x10u8 + i).collect();
        let row1: Vec<u8> = (0..8).map(|i| 0x20u8 + i).collect();
        let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        let (s3_url, seen) = spawn_seg_put_server(None, 0).await;
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(cfg, s3_url, 2, &mut buf, None);
        buf[..8].copy_from_slice(&row0);
        buf[8..16].copy_from_slice(&row1);
        let mac_secret = b"seg-secret";
        {
            let mut c = inner.control.lock().unwrap();
            c.mac_key = Some(mac_secret.to_vec());
            c.mac_key_derived = Some(kvs3_common::xxh3::kv_mac_key_from_secret(mac_secret));
        }
        attach_granted_kvcat(&inner, 2).await;
        let keys = vec![offload_key(1), offload_key(2)];
        let kids: Vec<String> = keys.iter().map(|k| key_id_string(k).unwrap()).collect();
        let job = make_put_job_classes(&inner, keys, &["shared", "shared"]);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
        assert_eq!(comp.ok, vec![true, true]);
        assert_eq!(comp.bytes, 16);
        assert_eq!(comp.release_token, 0);
        // Slot contents are untouched by the packed PUT.
        assert_eq!(&buf[0..8], row0.as_slice());
        assert_eq!(&buf[8..16], row1.as_slice());
        let recs = seen.lock().unwrap().clone();
        assert_eq!(recs.len(), 1);
        let rec = &recs[0];
        assert_eq!(rec.method, "PUT");
        assert!(
            rec.path.starts_with("/kv-test-bucket/seg/ns-placeholder/"),
            "{}",
            rec.path
        );
        assert_eq!(
            rec.headers.get("x-amz-meta-kv-seg").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            rec.headers.get("x-amz-meta-kv-ns").map(String::as_str),
            Some("ns-placeholder")
        );
        assert_eq!(
            rec.headers.get("x-amz-meta-kv-writer").map(String::as_str),
            Some("inst-1")
        );
        assert_eq!(
            rec.headers.get("x-amz-meta-kv-row").map(String::as_str),
            Some("8")
        );
        assert_eq!(
            rec.headers.get("x-amz-meta-kv-chunks").map(String::as_str),
            Some("2")
        );
        assert_eq!(
            rec.headers
                .get("x-amz-meta-kv-durability")
                .map(String::as_str),
            Some("durable")
        );
        let mut body = row0.clone();
        body.extend_from_slice(&row1);
        assert_eq!(rec.body, body);
        let ns_id = inner.current_ns_id();
        let derived = kvs3_common::xxh3::kv_mac_key_from_secret(mac_secret);
        let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
        let h1 = kvs3_common::xxh3::xxh3_hex(&row1);
        {
            let ctrl = inner.control.lock().unwrap();
            assert_eq!(ctrl.pending_publishes.len(), 2);
            let p0 = &ctrl.pending_publishes[0].1;
            let p1 = &ctrl.pending_publishes[1].1;
            assert_eq!(p0.key, kids[0]);
            assert_eq!(p1.key, kids[1]);
            assert_eq!(p0.seg, p1.seg);
            assert!(!p0.seg.is_empty());
            let parsed = kvs3_common::key::parse_segment_object_key(&p0.seg).unwrap();
            assert_eq!(parsed.ns, ns_id);
            assert_eq!(parsed.inst16.len(), 16);
            assert_eq!(p0.seg_off, 0);
            assert_eq!(p1.seg_off, 8);
            assert_eq!(p0.xxh3, h0);
            assert_eq!(p1.xxh3, h1);
            assert_eq!(p0.len, 8);
            assert_eq!(p0.durability, "durable");
            assert_eq!(
                p0.mac,
                kvs3_common::xxh3::kv_mac_hex_with_key(&derived, &ns_id, &kids[0], &h0)
            );
            assert_eq!(
                p1.mac,
                kvs3_common::xxh3::kv_mac_hex_with_key(&derived, &ns_id, &kids[1], &h1)
            );
        }
        assert_eq!(inner.metrics.put_seg_objects.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.put_seg_chunks.load(Ordering::Relaxed), 2);
        assert_eq!(inner.metrics.put_seg_fallbacks.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 16);
        assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 16);
        assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.put_durable_objects.load(Ordering::Relaxed), 2);
        assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 0);
        let stats = inner.stats_map();
        assert_eq!(stats.get("put_seg_objects"), Some(&1.0));
        assert_eq!(stats.get("put_seg_chunks"), Some(&2.0));
        assert_eq!(stats.get("put_seg_fallbacks"), Some(&0.0));
        assert_eq!(stats.get("put_physical_wa"), Some(&1.0));
    }

    #[tokio::test]
    async fn put_segment_temp_durability_uses_temp_bucket() {
        let row0 = vec![0u8; 8];
        let row1 = vec![1u8; 8];
        let mut cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        cfg["write_policy"]["durability"] = json!("temp");
        cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
        let (s3_url, seen) = spawn_seg_put_server(None, 0).await;
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(cfg, s3_url, 2, &mut buf, None);
        buf[..8].copy_from_slice(&row0);
        buf[8..16].copy_from_slice(&row1);
        attach_granted_kvcat(&inner, 2).await;
        let job = make_put_job(&inner, vec![offload_key(31), offload_key(32)]);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
        let recs = seen.lock().unwrap().clone();
        assert_eq!(recs.len(), 1);
        assert!(
            recs[0]
                .path
                .starts_with("/kv-temp-bucket/seg/ns-placeholder/"),
            "{}",
            recs[0].path
        );
        assert_eq!(
            recs[0]
                .headers
                .get("x-amz-meta-kv-durability")
                .map(String::as_str),
            Some("temp")
        );
        let ctrl = inner.control.lock().unwrap();
        assert_eq!(ctrl.pending_publishes.len(), 2);
        for (_, p) in ctrl.pending_publishes.iter() {
            assert_eq!(p.durability, "temp");
            assert!(!p.seg.is_empty());
        }
    }

    #[tokio::test]
    async fn put_segment_500_falls_back_to_per_key_puts() {
        let row0: Vec<u8> = (0..8).map(|i| 0x30u8 + i).collect();
        let row1: Vec<u8> = (0..8).map(|i| 0x40u8 + i).collect();
        let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        let (s3_url, seen) = spawn_seg_put_server(Some(500), 0).await;
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(cfg, s3_url, 2, &mut buf, None);
        buf[..8].copy_from_slice(&row0);
        buf[8..16].copy_from_slice(&row1);
        attach_granted_kvcat(&inner, 2).await;
        let keys = vec![offload_key(41), offload_key(42)];
        let kids: Vec<String> = keys.iter().map(|k| key_id_string(k).unwrap()).collect();
        let job = make_put_job(&inner, keys);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
        assert_eq!(comp.bytes, 16);
        let recs = seen.lock().unwrap().clone();
        assert_eq!(recs.len(), 4);
        let seg_calls: Vec<&FullReq> = recs
            .iter()
            .filter(|r| r.method == "PUT" && r.path.contains("/seg/"))
            .collect();
        assert_eq!(seg_calls.len(), 1);
        let legacy: Vec<&FullReq> = recs
            .iter()
            .filter(|r| r.method == "PUT" && !r.path.contains("/seg/"))
            .collect();
        assert_eq!(legacy.len(), 2);
        let delete_calls: Vec<&FullReq> = recs
            .iter()
            .filter(|r| r.method == "POST" && r.path.contains("delete="))
            .collect();
        assert_eq!(delete_calls.len(), 1);
        let delete_body = String::from_utf8_lossy(&delete_calls[0].body);
        assert!(delete_body.contains("<Key>seg/"), "{delete_body}");
        for (i, kid) in kids.iter().enumerate() {
            let rec = legacy.iter().find(|r| r.path.contains(kid)).unwrap();
            assert!(rec.path.starts_with("/kv-test-bucket/kv/"), "{}", rec.path);
            let expected = if i == 0 { &row0 } else { &row1 };
            assert_eq!(&rec.body, expected);
        }
        assert_eq!(inner.metrics.put_seg_fallbacks.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.put_seg_objects.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.put_seg_chunks.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 16);
        assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 3);
        assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 32);
        assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 16);
        assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 2);
        let stats = inner.stats_map();
        assert_eq!(stats.get("put_attempts"), Some(&3.0));
        assert_eq!(stats.get("put_attempt_bytes"), Some(&32.0));
        assert_eq!(stats.get("put_orphan_bytes"), Some(&16.0));
        assert_eq!(stats.get("put_physical_wa"), Some(&2.0));
        let ctrl = inner.control.lock().unwrap();
        assert_eq!(ctrl.pending_publishes.len(), 2);
        for (_, p) in ctrl.pending_publishes.iter() {
            assert!(p.seg.is_empty());
            assert_eq!(p.seg_off, 0);
            assert!(p.mac.is_empty());
        }
    }

    #[tokio::test]
    async fn put_segment_timeout_falls_back_to_per_key_puts() {
        let mut cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        cfg["io"]["put_timeout_ms"] = json!(100);
        let (s3_url, seen) = spawn_seg_put_server(None, 300).await;
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(cfg, s3_url, 2, &mut buf, None);
        attach_granted_kvcat(&inner, 2).await;
        let job = make_put_job(&inner, vec![offload_key(51), offload_key(52)]);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
        assert_eq!(inner.metrics.put_seg_fallbacks.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.put_seg_objects.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 3);
        assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 32);
        assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 16);
        assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 16);
        assert_eq!(inner.stats_map().get("put_physical_wa"), Some(&2.0));
        let recs = seen.lock().unwrap().clone();
        assert_eq!(recs.len(), 4);
        assert_eq!(
            recs.iter()
                .filter(|r| r.method == "PUT" && r.path.contains("/seg/"))
                .count(),
            1
        );
        assert_eq!(
            recs.iter()
                .filter(|r| r.method == "POST" && r.path.contains("delete="))
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn put_segment_max_chunks_splits_three_keys_into_two_groups() {
        let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        let (s3_url, seen) = spawn_seg_put_server(None, 0).await;
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(cfg, s3_url, 3, &mut buf, None);
        for (i, b) in buf.iter_mut().enumerate() {
            *b = i as u8;
        }
        attach_granted_kvcat(&inner, 3).await;
        let keys = vec![offload_key(61), offload_key(62), offload_key(63)];
        let kids: Vec<String> = keys.iter().map(|k| key_id_string(k).unwrap()).collect();
        let job = make_put_job(&inner, keys);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK, FAIL_OK]);
        assert_eq!(comp.bytes, 24);
        let recs = seen.lock().unwrap().clone();
        assert_eq!(recs.len(), 2);
        let seg_rec = recs.iter().find(|r| r.path.contains("/seg/")).unwrap();
        assert_eq!(
            seg_rec
                .headers
                .get("x-amz-meta-kv-chunks")
                .map(String::as_str),
            Some("2")
        );
        assert_eq!(seg_rec.body.len(), 16);
        let legacy_rec = recs.iter().find(|r| !r.path.contains("/seg/")).unwrap();
        assert!(legacy_rec.path.contains(&kids[2]), "{}", legacy_rec.path);
        assert_eq!(legacy_rec.body.len(), 8);
        assert_eq!(inner.metrics.put_seg_objects.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.put_seg_chunks.load(Ordering::Relaxed), 2);
        let ctrl = inner.control.lock().unwrap();
        assert_eq!(ctrl.pending_publishes.len(), 3);
        assert!(!ctrl.pending_publishes[0].1.seg.is_empty());
        assert!(!ctrl.pending_publishes[1].1.seg.is_empty());
        assert!(ctrl.pending_publishes[2].1.seg.is_empty());
    }

    #[tokio::test]
    async fn put_segment_disabled_for_single_row_modes_and_rdma() {
        let mut cases: Vec<(Value, usize)> = Vec::new();
        cases.push((set_segment_io(base_cfg(), 0, 268_435_456, 4), 2));
        cases.push((set_segment_io(base_cfg(), 1, 268_435_456, 4), 2));
        cases.push((set_segment_io(base_cfg(), 2, 268_435_456, 4), 1));
        for mode in ["get", "rdma"] {
            let mut c = set_segment_io(base_cfg(), 2, 268_435_456, 4);
            c["rdma"] = json!({"mode": mode});
            cases.push((c, 2));
        }
        for (cfg, n_keys) in cases {
            let (s3_url, seen) = spawn_seg_put_server(None, 0).await;
            let mut buf = Vec::new();
            let (_engine, inner) = setup_put_engine(cfg, s3_url, n_keys, &mut buf, None);
            attach_granted_kvcat(&inner, n_keys).await;
            let keys: Vec<Vec<u8>> = (0..n_keys).map(|i| offload_key(70 + i as u8)).collect();
            let job = make_put_job(&inner, keys);
            let comp = put::run_put_job(inner.clone(), job).await;
            assert_eq!(comp.failures, vec![FAIL_OK; n_keys]);
            let recs = seen.lock().unwrap().clone();
            assert_eq!(recs.len(), n_keys);
            for r in recs {
                assert!(r.path.starts_with("/kv-test-bucket/kv/"), "{}", r.path);
                assert!(!r.path.contains("/seg/"), "{}", r.path);
            }
            assert_eq!(inner.metrics.put_seg_objects.load(Ordering::Relaxed), 0);
            assert_eq!(inner.metrics.put_seg_fallbacks.load(Ordering::Relaxed), 0);
        }
    }

    #[tokio::test]
    async fn get_segment_contiguous_two_keys_single_range_request() {
        let ns_id = "ns-placeholder";
        let k1 = offload_key(101);
        let k2 = offload_key(102);
        let kid1 = key_id_string(&k1).unwrap();
        let kid2 = key_id_string(&k2).unwrap();
        let seg = test_segment_key(ns_id, &k1, 0);
        let row0: Vec<u8> = (0..8).map(|i| 0x50u8 + i).collect();
        let row1: Vec<u8> = (0..8).map(|i| 0x60u8 + i).collect();
        let mut object = row0.clone();
        object.extend_from_slice(&row1);
        let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
        let h1 = kvs3_common::xxh3::xxh3_hex(&row1);
        let entries = vec![
            seg_entry(&kid1, &seg, 0, &h0, "", ""),
            seg_entry(&kid2, &seg, 8, &h1, "", ""),
        ];
        let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        let (buf, recs, inner, comp, _hits) = run_segment_get(
            cfg,
            vec![k1, k2],
            entries,
            object,
            SegS3Mode::Range,
            200,
            0,
            None,
        )
        .await;
        assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
        assert_eq!(comp.ok, vec![true, true]);
        assert_eq!(comp.bytes, 16);
        assert_eq!(comp.release_token, 0);
        assert_eq!(&buf[0..8], row0.as_slice());
        assert_eq!(&buf[8..16], row1.as_slice());
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].method, "GET");
        assert!(
            recs[0]
                .path
                .starts_with("/kv-test-bucket/seg/ns-placeholder/"),
            "{}",
            recs[0].path
        );
        assert_eq!(
            recs[0].headers.get("range").map(String::as_str),
            Some("bytes=0-15")
        );
        assert!(!recs[0].headers.contains_key("x-rustfs-nixl-buffer"));
        assert_eq!(inner.metrics.get_seg_requests.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.get_seg_chunks.load(Ordering::Relaxed), 2);
        assert_eq!(
            inner.metrics.get_seg_range_ignored.load(Ordering::Relaxed),
            0
        );
        assert_eq!(inner.metrics.get_seg_map_fail.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.zero_copy_objects.load(Ordering::Relaxed), 2);
        assert_eq!(inner.metrics.zero_copy_bytes.load(Ordering::Relaxed), 16);
        assert_eq!(inner.metrics.bytes_get.load(Ordering::Relaxed), 16);
        {
            let b = inner.budget.lock().unwrap();
            assert_eq!(b.inflight_read_bytes, 0);
            assert_eq!(b.window_bytes(), 16.0);
        }
        {
            let c = inner.control.lock().unwrap();
            assert_eq!(c.report_buf.access.len(), 2);
        }
        let stats = inner.stats_map();
        assert_eq!(stats.get("get_seg_requests"), Some(&1.0));
        assert_eq!(stats.get("get_seg_chunks"), Some(&2.0));
        assert_eq!(stats.get("get_seg_range_ignored"), Some(&0.0));
        assert_eq!(stats.get("get_seg_map_fail"), Some(&0.0));
    }

    #[tokio::test]
    async fn get_segment_gap_merge_split_and_zero_gap() {
        let ns_id = "ns-placeholder";
        // gap = 2 rows <= 4: one request covering bytes=0-31.
        {
            let k1 = offload_key(111);
            let k2 = offload_key(112);
            let kid1 = key_id_string(&k1).unwrap();
            let kid2 = key_id_string(&k2).unwrap();
            let seg = test_segment_key(ns_id, &k1, 0);
            let mut object = vec![0u8; 32];
            let row0: Vec<u8> = (0..8).map(|i| 0x11u8 + i).collect();
            let row1: Vec<u8> = (0..8).map(|i| 0x21u8 + i).collect();
            object[..8].copy_from_slice(&row0);
            object[24..32].copy_from_slice(&row1);
            let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
            let h1 = kvs3_common::xxh3::xxh3_hex(&row1);
            let entries = vec![
                seg_entry(&kid1, &seg, 0, &h0, "", ""),
                seg_entry(&kid2, &seg, 24, &h1, "", ""),
            ];
            let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
            let (buf, recs, _inner, comp, _) = run_segment_get(
                cfg,
                vec![k1, k2],
                entries,
                object,
                SegS3Mode::Range,
                200,
                0,
                None,
            )
            .await;
            assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
            assert_eq!(recs.len(), 1);
            assert_eq!(
                recs[0].headers.get("range").map(String::as_str),
                Some("bytes=0-31")
            );
            assert_eq!(&buf[0..8], row0.as_slice());
            assert_eq!(&buf[8..16], row1.as_slice());
        }
        // gap = 5 rows > default 4: two separate requests.
        {
            let k1 = offload_key(113);
            let k2 = offload_key(114);
            let kid1 = key_id_string(&k1).unwrap();
            let kid2 = key_id_string(&k2).unwrap();
            let seg = test_segment_key(ns_id, &k1, 0);
            let mut object = vec![0u8; 56];
            let row0: Vec<u8> = (0..8).map(|i| 0x31u8 + i).collect();
            let row1: Vec<u8> = (0..8).map(|i| 0x41u8 + i).collect();
            object[..8].copy_from_slice(&row0);
            object[48..56].copy_from_slice(&row1);
            let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
            let h1 = kvs3_common::xxh3::xxh3_hex(&row1);
            let entries = vec![
                seg_entry(&kid1, &seg, 0, &h0, "", ""),
                seg_entry(&kid2, &seg, 48, &h1, "", ""),
            ];
            let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
            let (buf, recs, _inner, comp, _) = run_segment_get(
                cfg,
                vec![k1, k2],
                entries,
                object,
                SegS3Mode::Range,
                200,
                0,
                None,
            )
            .await;
            assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
            assert_eq!(recs.len(), 2);
            let ranges: std::collections::HashSet<String> = recs
                .iter()
                .filter_map(|r| r.headers.get("range").cloned())
                .collect();
            assert!(ranges.contains("bytes=0-7"), "{ranges:?}");
            assert!(ranges.contains("bytes=48-55"), "{ranges:?}");
            assert_eq!(&buf[0..8], row0.as_slice());
            assert_eq!(&buf[8..16], row1.as_slice());
        }
        // segment_gap_max_rows = 0: even a 1-row gap is split.
        {
            let k1 = offload_key(115);
            let k2 = offload_key(116);
            let kid1 = key_id_string(&k1).unwrap();
            let kid2 = key_id_string(&k2).unwrap();
            let seg = test_segment_key(ns_id, &k1, 0);
            let mut object = vec![0u8; 24];
            let row0: Vec<u8> = (0..8).map(|i| 0x51u8 + i).collect();
            let row1: Vec<u8> = (0..8).map(|i| 0x61u8 + i).collect();
            object[..8].copy_from_slice(&row0);
            object[16..24].copy_from_slice(&row1);
            let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
            let h1 = kvs3_common::xxh3::xxh3_hex(&row1);
            let entries = vec![
                seg_entry(&kid1, &seg, 0, &h0, "", ""),
                seg_entry(&kid2, &seg, 16, &h1, "", ""),
            ];
            let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 0);
            let (buf, recs, _inner, comp, _) = run_segment_get(
                cfg,
                vec![k1, k2],
                entries,
                object,
                SegS3Mode::Range,
                200,
                0,
                None,
            )
            .await;
            assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
            assert_eq!(recs.len(), 2);
            let ranges: std::collections::HashSet<String> = recs
                .iter()
                .filter_map(|r| r.headers.get("range").cloned())
                .collect();
            assert!(ranges.contains("bytes=0-7"), "{ranges:?}");
            assert!(ranges.contains("bytes=16-23"), "{ranges:?}");
            assert_eq!(&buf[0..8], row0.as_slice());
            assert_eq!(&buf[8..16], row1.as_slice());
        }
    }

    #[tokio::test]
    async fn get_segment_range_ignored_200_fallback_counts() {
        let ns_id = "ns-placeholder";
        let k1 = offload_key(121);
        let k2 = offload_key(122);
        let kid1 = key_id_string(&k1).unwrap();
        let kid2 = key_id_string(&k2).unwrap();
        let seg = test_segment_key(ns_id, &k1, 0);
        let row0: Vec<u8> = (0..8).map(|i| 0x71u8 + i).collect();
        let row1: Vec<u8> = (0..8).map(|i| 0x81u8 + i).collect();
        let mut object = row0.clone();
        object.extend_from_slice(&row1);
        let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
        let h1 = kvs3_common::xxh3::xxh3_hex(&row1);
        let entries = vec![
            seg_entry(&kid1, &seg, 0, &h0, "", ""),
            seg_entry(&kid2, &seg, 8, &h1, "", ""),
        ];
        let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        let (buf, _recs, inner, comp, _) = run_segment_get(
            cfg,
            vec![k1, k2],
            entries,
            object.clone(),
            SegS3Mode::IgnoreRange,
            200,
            0,
            None,
        )
        .await;
        assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
        assert_eq!(&buf[0..8], row0.as_slice());
        assert_eq!(&buf[8..16], row1.as_slice());
        assert_eq!(
            inner.metrics.get_seg_range_ignored.load(Ordering::Relaxed),
            1
        );
        assert_eq!(inner.metrics.get_seg_requests.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn get_segment_416_500_and_timeout_are_transient_without_absent() {
        let ns_id = "ns-placeholder";
        let k1 = offload_key(131);
        let k2 = offload_key(132);
        let kid1 = key_id_string(&k1).unwrap();
        let kid2 = key_id_string(&k2).unwrap();
        let seg = test_segment_key(ns_id, &k1, 0);
        let row0 = vec![1u8; 8];
        let row1 = vec![2u8; 8];
        let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
        let h1 = kvs3_common::xxh3::xxh3_hex(&row1);
        let entries = vec![
            seg_entry(&kid1, &seg, 0, &h0, "", ""),
            seg_entry(&kid2, &seg, 8, &h1, "", ""),
        ];
        let mut object = row0.clone();
        object.extend_from_slice(&row1);
        let cases = [
            SegS3Mode::Status(416),
            SegS3Mode::Status(500),
            SegS3Mode::DelayRange(Duration::from_millis(300)),
        ];
        for mode in cases {
            let mut cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
            cfg["io"]["get_timeout_ms"] = json!(100);
            let (_buf, _recs, inner, comp, _) = run_segment_get(
                cfg,
                vec![k1.clone(), k2.clone()],
                entries.clone(),
                object.clone(),
                mode,
                200,
                0,
                None,
            )
            .await;
            assert_eq!(comp.failures, vec![FAIL_TRANSIENT, FAIL_TRANSIENT]);
            assert_eq!(comp.ok, vec![false, false]);
            assert_eq!(comp.bytes, 0);
            assert_eq!(comp.release_token, 0);
            assert_eq!(
                inner.presence.read().unwrap().absent_count(mono_now_ms()),
                0
            );
            assert_eq!(inner.presence.read().unwrap().cooldown_count(), 0);
            assert_eq!(inner.metrics.get_seg_requests.load(Ordering::Relaxed), 1);
            assert_eq!(inner.metrics.get_seg_chunks.load(Ordering::Relaxed), 2);
            let now_s = mono_now_ms() as f64 / 1000.0;
            assert!(inner.breaker.lock().unwrap().window_counts(now_s).1 >= 1);
            let b = inner.budget.lock().unwrap();
            assert_eq!(b.inflight_read_bytes, 0);
            assert_eq!(b.window_bytes(), 0.0);
        }
    }

    #[tokio::test]
    async fn get_segment_404_marks_absent_not_found() {
        let ns_id = "ns-placeholder";
        let k1 = offload_key(141);
        let kid1 = key_id_string(&k1).unwrap();
        let seg = test_segment_key(ns_id, &k1, 0);
        let row0 = vec![3u8; 8];
        let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
        let entries = vec![seg_entry(&kid1, &seg, 0, &h0, "", "")];
        let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        let (_buf, _recs, inner, comp, _) = run_segment_get(
            cfg,
            vec![k1],
            entries,
            row0,
            SegS3Mode::Status(404),
            200,
            0,
            None,
        )
        .await;
        assert_eq!(comp.failures, vec![FAIL_NOT_FOUND]);
        assert_eq!(
            inner.presence.read().unwrap().absent_count(mono_now_ms()),
            1
        );
    }

    #[tokio::test]
    async fn get_segment_partial_row_xxh3_and_mac_verify() {
        let ns_id = "ns-placeholder";
        let mac_secret = b"get-seg-secret";
        let derived = kvs3_common::xxh3::kv_mac_key_from_secret(mac_secret);
        // Row 0 corrupt xxh3, row 1 good with valid MAC.
        {
            let k1 = offload_key(151);
            let k2 = offload_key(152);
            let kid1 = key_id_string(&k1).unwrap();
            let kid2 = key_id_string(&k2).unwrap();
            let seg = test_segment_key(ns_id, &k1, 0);
            let row0: Vec<u8> = (0..8).map(|i| 0x91u8 + i).collect();
            let row1: Vec<u8> = (0..8).map(|i| 0xA1u8 + i).collect();
            let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
            let h1 = kvs3_common::xxh3::xxh3_hex(&row1);
            let mac1 = kvs3_common::xxh3::kv_mac_hex_with_key(&derived, ns_id, &kid2, &h1);
            let mut object = row0.clone();
            object.extend_from_slice(&row1);
            // Corrupt row0 in the response body while metadata keeps h0.
            object[0] ^= 0xff;
            let entries = vec![
                seg_entry(&kid1, &seg, 0, &h0, "", ""),
                seg_entry(&kid2, &seg, 8, &h1, &mac1, ""),
            ];
            let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
            let (url, _seen) = spawn_seg_s3(SegS3Mode::Range, object.clone()).await;
            let mut buf = Vec::new();
            let (_engine, inner) = setup_get_engine(cfg, url, 2, &mut buf);
            {
                let mut c = inner.control.lock().unwrap();
                c.mac_key = Some(mac_secret.to_vec());
                c.mac_key_derived = Some(derived);
            }
            let hits = attach_segmap_kvcat(&inner, 200, segmap_body(entries), 0).await;
            let job = make_get_job(&inner, vec![k1, k2]);
            let comp = get::run_get_job(inner.clone(), job).await;
            assert_eq!(comp.failures, vec![FAIL_CORRUPT, FAIL_OK]);
            assert_eq!(comp.ok, vec![false, true]);
            assert_eq!(comp.bytes, 8);
            assert_eq!(
                inner.presence.read().unwrap().absent_count(mono_now_ms()),
                1
            );
            assert_eq!(inner.metrics.verify_fail_count("seg_xxh3"), 1);
            assert_eq!(inner.metrics.verify_fail_count("seg_mac"), 0);
            assert_eq!(inner.metrics.zero_copy_objects.load(Ordering::Relaxed), 1);
            assert_eq!(&buf[8..16], row1.as_slice());
            assert_eq!(hits.load(Ordering::SeqCst), 1);
        }
        // Row 0 bad MAC, row 1 good MAC (both xxh3 correct).
        {
            let k1 = offload_key(153);
            let k2 = offload_key(154);
            let kid1 = key_id_string(&k1).unwrap();
            let kid2 = key_id_string(&k2).unwrap();
            let seg = test_segment_key(ns_id, &k1, 0);
            let row0: Vec<u8> = (0..8).map(|i| 0xB1u8 + i).collect();
            let row1: Vec<u8> = (0..8).map(|i| 0xC1u8 + i).collect();
            let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
            let h1 = kvs3_common::xxh3::xxh3_hex(&row1);
            let mac0 = "deadbeef".to_string();
            let mac1 = kvs3_common::xxh3::kv_mac_hex_with_key(&derived, ns_id, &kid2, &h1);
            let mut object = row0.clone();
            object.extend_from_slice(&row1);
            let entries = vec![
                seg_entry(&kid1, &seg, 0, &h0, &mac0, ""),
                seg_entry(&kid2, &seg, 8, &h1, &mac1, ""),
            ];
            let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
            let (url, _seen) = spawn_seg_s3(SegS3Mode::Range, object).await;
            let mut buf = Vec::new();
            let (_engine, inner) = setup_get_engine(cfg, url, 2, &mut buf);
            {
                let mut c = inner.control.lock().unwrap();
                c.mac_key = Some(mac_secret.to_vec());
                c.mac_key_derived = Some(derived);
            }
            attach_segmap_kvcat(&inner, 200, segmap_body(entries), 0).await;
            let job = make_get_job(&inner, vec![k1, k2]);
            let comp = get::run_get_job(inner.clone(), job).await;
            assert_eq!(comp.failures, vec![FAIL_CORRUPT, FAIL_OK]);
            assert_eq!(inner.metrics.verify_fail_count("seg_mac"), 1);
            assert_eq!(
                inner.presence.read().unwrap().absent_count(mono_now_ms()),
                1
            );
            assert_eq!(&buf[8..16], row1.as_slice());
        }
    }

    #[tokio::test]
    async fn get_segment_temp_durability_uses_temp_bucket() {
        let ns_id = "ns-placeholder";
        let k1 = offload_key(161);
        let kid1 = key_id_string(&k1).unwrap();
        let seg = test_segment_key(ns_id, &k1, 0);
        let row0 = vec![0x55u8; 8];
        let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
        let entries = vec![seg_entry(&kid1, &seg, 0, &h0, "", "temp")];
        let mut cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
        let (buf, recs, _inner, comp, _) = run_segment_get(
            cfg,
            vec![k1],
            entries,
            row0.clone(),
            SegS3Mode::Range,
            200,
            0,
            None,
        )
        .await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(&buf[0..8], row0.as_slice());
        assert_eq!(recs.len(), 1);
        assert!(
            recs[0]
                .path
                .starts_with("/kv-temp-bucket/seg/ns-placeholder/"),
            "{}",
            recs[0].path
        );
    }

    #[tokio::test]
    async fn get_segment_segmap_empty_and_legacy_entries_use_legacy_get() {
        let ns_id = "ns-placeholder";
        let k1 = offload_key(171);
        let kid1 = key_id_string(&k1).unwrap();
        let row0: Vec<u8> = (0..8).map(|i| 0xD1u8 + i).collect();
        let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
        // Empty segmap response means legacy fetch_one handles the key.
        let body0 = Vec::new();
        let body_seg_empty = vec![json!({"key":kid1,"seg":"","seg_off":0})];
        for entries_case in [body0, body_seg_empty] {
            let (s3_url, seen) = spawn_full_http_server({
                let ns_srv = ns_id.to_string();
                let kid_srv = kid1.clone();
                let row_srv = row0.clone();
                let h_srv = h0.clone();
                move |req| {
                    if req.method == "GET" {
                        FullResp::new(200)
                            .header("x-amz-meta-kv-ns", ns_srv.clone())
                            .header("x-amz-meta-kv-key", kid_srv.clone())
                            .header("x-amz-meta-kv-parent", "-")
                            .header("x-amz-meta-kv-xxh3", h_srv.clone())
                            .body(row_srv.clone())
                    } else {
                        FullResp::new(404).body(b"{}".to_vec())
                    }
                }
            })
            .await;
            let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
            let mut buf = Vec::new();
            let (_engine, inner) = setup_get_engine(cfg, s3_url, 1, &mut buf);
            let hits = attach_segmap_kvcat(&inner, 200, segmap_body(entries_case), 0).await;
            let job = make_get_job(&inner, vec![k1.clone()]);
            let comp = get::run_get_job(inner.clone(), job).await;
            assert_eq!(comp.failures, vec![FAIL_OK]);
            assert_eq!(&buf[0..8], row0.as_slice());
            assert_eq!(hits.load(Ordering::SeqCst), 1);
            assert_eq!(inner.metrics.get_seg_requests.load(Ordering::Relaxed), 0);
            let recs = seen.lock().unwrap().clone();
            assert_eq!(recs.len(), 1);
            assert!(
                recs[0].path.starts_with("/kv-test-bucket/kv/"),
                "{}",
                recs[0].path
            );
            assert!(!recs[0].headers.contains_key("range"));
        }
    }

    #[tokio::test]
    async fn get_segment_segmap_failure_and_timeout_fail_job_without_s3() {
        let ns_id = "ns-placeholder";
        let k1 = offload_key(181);
        let kid1 = key_id_string(&k1).unwrap();
        let seg = test_segment_key(ns_id, &k1, 0);
        let row0 = vec![0x77u8; 8];
        let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
        let entries = vec![seg_entry(&kid1, &seg, 0, &h0, "", "")];
        let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        // kvcat HTTP 500 -> whole job FAIL_TRANSIENT, no S3 request.
        let (_buf, recs, inner, comp, hits) = run_segment_get(
            cfg.clone(),
            vec![k1.clone()],
            entries.clone(),
            row0.clone(),
            SegS3Mode::Range,
            500,
            0,
            None,
        )
        .await;
        assert_eq!(comp.failures, vec![FAIL_TRANSIENT]);
        assert_eq!(comp.ok, vec![false]);
        assert_eq!(comp.bytes, 0);
        assert_eq!(comp.release_token, 0);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(inner.metrics.get_seg_map_fail.load(Ordering::Relaxed), 1);
        assert!(recs.is_empty(), "no S3 GET on segmap failure");
        assert_eq!(
            inner.presence.read().unwrap().absent_count(mono_now_ms()),
            0
        );
        // Slow segmap past job deadline -> segmap fail transient.
        let (_buf2, recs2, inner2, comp2, hits2) = run_segment_get(
            cfg,
            vec![k1],
            entries,
            row0,
            SegS3Mode::Range,
            200,
            400,
            Some(100),
        )
        .await;
        assert_eq!(comp2.failures, vec![FAIL_TRANSIENT]);
        assert_eq!(hits2.load(Ordering::SeqCst), 1);
        assert_eq!(inner2.metrics.get_seg_map_fail.load(Ordering::Relaxed), 1);
        assert!(recs2.is_empty());
    }

    #[tokio::test]
    async fn get_segment_disabled_and_rdma_mode_skip_segmap() {
        let ns_id = "ns-placeholder";
        let k1 = offload_key(191);
        let kid1 = key_id_string(&k1).unwrap();
        let row0: Vec<u8> = (0..8).map(|i| 0xE1u8 + i).collect();
        let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
        let cases: Vec<(Value, bool)> = vec![
            (set_segment_io(base_cfg(), 0, 268_435_456, 4), false),
            (set_segment_io(base_cfg(), 1, 268_435_456, 4), false),
            (
                {
                    let mut c = set_segment_io(base_cfg(), 2, 268_435_456, 4);
                    c["rdma"] = json!({"mode": "get"});
                    c
                },
                true,
            ),
        ];
        for (cfg, with_rdma) in cases {
            let (s3_url, seen) = spawn_full_http_server({
                let ns_srv = ns_id.to_string();
                let kid_srv = kid1.clone();
                let row_srv = row0.clone();
                let h_srv = h0.clone();
                move |req| {
                    if req.method == "GET" {
                        FullResp::new(200)
                            .header("x-amz-meta-kv-ns", ns_srv.clone())
                            .header("x-amz-meta-kv-key", kid_srv.clone())
                            .header("x-amz-meta-kv-parent", "-")
                            .header("x-amz-meta-kv-xxh3", h_srv.clone())
                            .body(row_srv.clone())
                    } else {
                        FullResp::new(404).body(b"{}".to_vec())
                    }
                }
            })
            .await;
            let mut buf = Vec::new();
            let (_engine, inner) = setup_get_engine(cfg, s3_url, 1, &mut buf);
            let hits = attach_segmap_kvcat(&inner, 500, "{}".to_string(), 0).await;
            let job = make_get_job(&inner, vec![k1.clone()]);
            let comp = get::run_get_job(inner.clone(), job).await;
            assert_eq!(comp.failures, vec![FAIL_OK]);
            assert_eq!(hits.load(Ordering::SeqCst), 0, "segmap must not be called");
            assert_eq!(inner.metrics.get_seg_map_fail.load(Ordering::Relaxed), 0);
            assert_eq!(&buf[0..8], row0.as_slice());
            let recs = seen.lock().unwrap().clone();
            assert_eq!(recs.len(), 1);
            assert!(
                recs[0].path.starts_with("/kv-test-bucket/kv/"),
                "{}",
                recs[0].path
            );
            assert!(!recs[0].headers.contains_key("range"));
            if with_rdma {
                assert!(recs[0].headers.contains_key("x-rustfs-nixl-buffer"));
            }
        }
    }

    #[tokio::test]
    async fn get_segment_fail_fast_stops_later_tasks() {
        let ns_id = "ns-placeholder";
        let k1 = offload_key(201);
        let k2 = offload_key(202);
        let k3 = offload_key(203);
        let kid1 = key_id_string(&k1).unwrap();
        let kid2 = key_id_string(&k2).unwrap();
        let seg = test_segment_key(ns_id, &k1, 0);
        let row0 = vec![0x12u8; 8];
        let row1 = vec![0x34u8; 8];
        let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
        let h1 = kvs3_common::xxh3::xxh3_hex(&row1);
        let mut object = row0.clone();
        object.extend_from_slice(&row1);
        let entries = vec![
            seg_entry(&kid1, &seg, 0, &h0, "", ""),
            seg_entry(&kid2, &seg, 8, &h1, "", ""),
        ];
        let mut cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        cfg["io"]["max_inflight_reads"] = json!(1);
        let (s3_url, seen) = spawn_seg_s3(SegS3Mode::Status(500), object).await;
        let mut buf = Vec::new();
        let (_engine, inner) = setup_get_engine(cfg, s3_url, 3, &mut buf);
        attach_segmap_kvcat(&inner, 200, segmap_body(entries), 0).await;
        let job = make_get_job(&inner, vec![k1, k2, k3]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(
            comp.failures,
            vec![FAIL_TRANSIENT, FAIL_TRANSIENT, FAIL_CANCELLED]
        );
        let recs = seen.lock().unwrap().clone();
        assert_eq!(recs.len(), 1, "later legacy task must not be dispatched");
        assert!(recs[0].path.contains("/seg/"), "{}", recs[0].path);
        let _ = ns_id;
    }

    #[tokio::test]
    async fn write_durability_temp_gauge_reflects_map_and_fallback() {
        let engine = make_engine();
        assert_eq!(
            engine
                .inner
                .metrics
                .write_durability_temp
                .load(Ordering::Relaxed),
            1
        );
        assert_eq!(
            engine.inner.stats_map().get("write_durability_temp"),
            Some(&1.0)
        );
        let mut cfg_empty = base_cfg();
        cfg_empty["write_policy"]["durability_by_class"] = json!({});
        let engine_empty = make_engine_v(cfg_empty);
        assert_eq!(
            engine_empty
                .inner
                .metrics
                .write_durability_temp
                .load(Ordering::Relaxed),
            0
        );
        let mut cfg_temp = base_cfg();
        cfg_temp["write_policy"]["durability"] = json!("temp");
        cfg_temp["write_policy"]["durability_by_class"] = json!({});
        let engine_temp = make_engine_v(cfg_temp);
        assert_eq!(
            engine_temp
                .inner
                .metrics
                .write_durability_temp
                .load(Ordering::Relaxed),
            1
        );
    }

    #[tokio::test]
    async fn put_durability_by_class_routes_http_buckets_headers_and_counts() {
        let (s3_url, seen) = spawn_full_http_server(|req| {
            if req.method == "PUT" {
                FullResp::new(200)
            } else {
                FullResp::new(404).body(b"{}".to_vec())
            }
        })
        .await;
        let mut cfg = base_cfg();
        cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(cfg, s3_url, 3, &mut buf, None);
        for (i, b) in buf.iter_mut().enumerate() {
            *b = i as u8;
        }
        attach_granted_kvcat(&inner, 3).await;
        let keys = vec![offload_key(111), offload_key(112), offload_key(113)];
        let kids: Vec<String> = keys.iter().map(|k| key_id_string(k).unwrap()).collect();
        let job = make_put_job_classes(&inner, keys, &["auto", "session", "shared"]);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK, FAIL_OK]);
        assert_eq!(comp.bytes, 24);
        {
            let recs = seen.lock().unwrap();
            assert_eq!(recs.len(), 3);
            for (i, kid) in kids.iter().enumerate() {
                let rec = recs.iter().find(|r| r.path.contains(kid)).unwrap();
                let expected_dur = if i == 2 { "durable" } else { "temp" };
                let expected_bucket = if i == 2 {
                    "/kv-test-bucket/"
                } else {
                    "/kv-temp-bucket/"
                };
                assert!(rec.path.starts_with(expected_bucket), "{}", rec.path);
                assert_eq!(
                    rec.headers
                        .get("x-amz-meta-kv-durability")
                        .map(String::as_str),
                    Some(expected_dur)
                );
            }
        }
        {
            let ctrl = inner.control.lock().unwrap();
            assert_eq!(ctrl.pending_publishes.len(), 3);
            for (_, p) in ctrl.pending_publishes.iter() {
                if p.key == kids[2] {
                    assert_eq!(p.durability, "durable");
                } else {
                    assert_eq!(p.durability, "temp");
                }
            }
        }
        assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 2);
        assert_eq!(inner.metrics.put_durable_objects.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 3);
        assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 24);
        assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 24);

        // Without temp_bucket, temp keys stay in the main bucket but keep
        // temp headers/ObjMeta and counts.
        let (s3_url2, seen2) = spawn_full_http_server(|req| {
            if req.method == "PUT" {
                FullResp::new(200)
            } else {
                FullResp::new(404).body(b"{}".to_vec())
            }
        })
        .await;
        let mut buf2 = Vec::new();
        let (_engine2, inner2) = setup_put_engine(base_cfg(), s3_url2, 2, &mut buf2, None);
        attach_granted_kvcat(&inner2, 2).await;
        let keys2 = vec![offload_key(114), offload_key(115)];
        let kid2: Vec<String> = keys2.iter().map(|k| key_id_string(k).unwrap()).collect();
        let job2 = make_put_job_classes(&inner2, keys2, &["auto", "shared"]);
        let comp2 = put::run_put_job(inner2.clone(), job2).await;
        assert_eq!(comp2.failures, vec![FAIL_OK, FAIL_OK]);
        {
            let recs = seen2.lock().unwrap();
            assert_eq!(recs.len(), 2);
            for rec in recs.iter() {
                assert!(rec.path.starts_with("/kv-test-bucket/"), "{}", rec.path);
            }
            let auto_rec = recs.iter().find(|r| r.path.contains(&kid2[0])).unwrap();
            let shared_rec = recs.iter().find(|r| r.path.contains(&kid2[1])).unwrap();
            assert_eq!(
                auto_rec
                    .headers
                    .get("x-amz-meta-kv-durability")
                    .map(String::as_str),
                Some("temp")
            );
            assert_eq!(
                shared_rec
                    .headers
                    .get("x-amz-meta-kv-durability")
                    .map(String::as_str),
                Some("durable")
            );
        }
        assert_eq!(inner2.metrics.put_temp_objects.load(Ordering::Relaxed), 1);
        assert_eq!(
            inner2.metrics.put_durable_objects.load(Ordering::Relaxed),
            1
        );

        // Unknown/empty classes fall back to write_policy.durability.
        let (s3_url3, seen3) = spawn_full_http_server(|req| {
            if req.method == "PUT" {
                FullResp::new(200)
            } else {
                FullResp::new(404).body(b"{}".to_vec())
            }
        })
        .await;
        let mut cfg3 = base_cfg();
        cfg3["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
        let mut buf3 = Vec::new();
        let (_engine3, inner3) = setup_put_engine(cfg3, s3_url3, 4, &mut buf3, None);
        attach_granted_kvcat(&inner3, 4).await;
        let keys3 = vec![
            offload_key(116),
            offload_key(117),
            offload_key(118),
            offload_key(119),
        ];
        let kid3: Vec<String> = keys3.iter().map(|k| key_id_string(k).unwrap()).collect();
        let job3 = make_put_job_classes(&inner3, keys3, &["unknown", "", "shared", "auto"]);
        let comp3 = put::run_put_job(inner3.clone(), job3).await;
        assert_eq!(comp3.failures, vec![FAIL_OK, FAIL_OK, FAIL_OK, FAIL_OK]);
        {
            let recs = seen3.lock().unwrap();
            assert_eq!(recs.len(), 4);
            for (i, kid) in kid3.iter().enumerate() {
                let rec = recs.iter().find(|r| r.path.contains(kid)).unwrap();
                if i == 3 {
                    assert!(rec.path.starts_with("/kv-temp-bucket/"), "{}", rec.path);
                    assert_eq!(
                        rec.headers
                            .get("x-amz-meta-kv-durability")
                            .map(String::as_str),
                        Some("temp")
                    );
                } else {
                    assert!(rec.path.starts_with("/kv-test-bucket/"), "{}", rec.path);
                    assert_eq!(
                        rec.headers
                            .get("x-amz-meta-kv-durability")
                            .map(String::as_str),
                        Some("durable")
                    );
                }
            }
        }
        assert_eq!(inner3.metrics.put_temp_objects.load(Ordering::Relaxed), 1);
        assert_eq!(
            inner3.metrics.put_durable_objects.load(Ordering::Relaxed),
            3
        );

        // Explicit empty map disables class routing; fallback durability=temp
        // applies to every class.
        let (s3_url4, seen4) = spawn_full_http_server(|req| {
            if req.method == "PUT" {
                FullResp::new(200)
            } else {
                FullResp::new(404).body(b"{}".to_vec())
            }
        })
        .await;
        let mut cfg4 = base_cfg();
        cfg4["write_policy"]["durability"] = json!("temp");
        cfg4["write_policy"]["durability_by_class"] = json!({});
        cfg4["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
        let mut buf4 = Vec::new();
        let (_engine4, inner4) = setup_put_engine(cfg4, s3_url4, 2, &mut buf4, None);
        attach_granted_kvcat(&inner4, 2).await;
        let job4 = make_put_job_classes(
            &inner4,
            vec![offload_key(120), offload_key(121)],
            &["shared", "auto"],
        );
        let comp4 = put::run_put_job(inner4.clone(), job4).await;
        assert_eq!(comp4.failures, vec![FAIL_OK, FAIL_OK]);
        {
            let recs = seen4.lock().unwrap();
            assert_eq!(recs.len(), 2);
            for rec in recs.iter() {
                assert!(rec.path.starts_with("/kv-temp-bucket/"), "{}", rec.path);
                assert_eq!(
                    rec.headers
                        .get("x-amz-meta-kv-durability")
                        .map(String::as_str),
                    Some("temp")
                );
            }
        }
        assert_eq!(inner4.metrics.put_temp_objects.load(Ordering::Relaxed), 2);
        assert_eq!(
            inner4.metrics.put_durable_objects.load(Ordering::Relaxed),
            0
        );
    }

    #[tokio::test]
    async fn put_http_503_retry_counts_attempts_bytes_and_wa() {
        let pattern = put_pattern();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_srv = calls.clone();
        let (s3_url, seen) = spawn_full_http_server(move |req| {
            if req.method == "PUT" {
                let n = calls_srv.fetch_add(1, Ordering::SeqCst);
                if n < 2 {
                    FullResp::new(503)
                } else {
                    FullResp::new(200)
                }
            } else {
                FullResp::new(404).body(b"{}".to_vec())
            }
        })
        .await;
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(base_cfg(), s3_url, 1, &mut buf, None);
        buf.copy_from_slice(&pattern);
        attach_granted_kvcat(&inner, 1).await;
        let job = make_put_job_classes(&inner, vec![offload_key(122)], &["shared"]);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(seen.lock().unwrap().len(), 3);
        assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 3);
        assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 24);
        assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 8);
        assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.put_durable_objects.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 0);
        assert_eq!(inner.stats_map().get("put_physical_wa"), Some(&3.0));
    }

    #[tokio::test]
    async fn put_segment_groups_break_on_durability_change() {
        let cfg = set_segment_io(base_cfg(), 8, 268_435_456, 4);
        let mut cfg = cfg;
        cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
        let (s3_url, seen) = spawn_seg_put_server(None, 0).await;
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(cfg, s3_url, 4, &mut buf, None);
        for (i, b) in buf.iter_mut().enumerate() {
            *b = i as u8;
        }
        attach_granted_kvcat(&inner, 4).await;
        let keys = vec![
            offload_key(123),
            offload_key(124),
            offload_key(125),
            offload_key(126),
        ];
        let job = make_put_job_classes(&inner, keys, &["shared", "shared", "auto", "auto"]);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK; 4]);
        assert_eq!(comp.bytes, 32);
        {
            let recs = seen.lock().unwrap();
            assert_eq!(recs.len(), 2);
            let mut main_seg = 0;
            let mut temp_seg = 0;
            for r in recs.iter() {
                assert_eq!(r.method, "PUT");
                assert!(r.path.contains("/seg/"), "{}", r.path);
                if r.path.starts_with("/kv-test-bucket/") {
                    main_seg += 1;
                    assert_eq!(
                        r.headers
                            .get("x-amz-meta-kv-durability")
                            .map(String::as_str),
                        Some("durable")
                    );
                    assert_eq!(
                        r.headers.get("x-amz-meta-kv-chunks").map(String::as_str),
                        Some("2")
                    );
                } else {
                    assert!(r.path.starts_with("/kv-temp-bucket/"), "{}", r.path);
                    temp_seg += 1;
                    assert_eq!(
                        r.headers
                            .get("x-amz-meta-kv-durability")
                            .map(String::as_str),
                        Some("temp")
                    );
                    assert_eq!(
                        r.headers.get("x-amz-meta-kv-chunks").map(String::as_str),
                        Some("2")
                    );
                }
            }
            assert_eq!(main_seg, 1);
            assert_eq!(temp_seg, 1);
        }
        {
            let ctrl = inner.control.lock().unwrap();
            assert_eq!(ctrl.pending_publishes.len(), 4);
            let segs: std::collections::HashSet<String> = ctrl
                .pending_publishes
                .iter()
                .map(|(_, p)| p.seg.clone())
                .collect();
            assert_eq!(segs.len(), 2);
            for (_, p) in ctrl.pending_publishes.iter() {
                if p.class == "shared" {
                    assert_eq!(p.durability, "durable");
                } else {
                    assert_eq!(p.durability, "temp");
                }
            }
        }
        assert_eq!(inner.metrics.put_seg_objects.load(Ordering::Relaxed), 2);
        assert_eq!(inner.metrics.put_seg_chunks.load(Ordering::Relaxed), 4);
        assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 2);
        assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 32);
        assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 32);
        assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 2);
        assert_eq!(inner.metrics.put_durable_objects.load(Ordering::Relaxed), 2);
        assert_eq!(inner.stats_map().get("put_physical_wa"), Some(&1.0));
        // Direct helper check: durability changes split contiguous runs before
        // max_chunks/size grouping.
        let vals = vec![0usize, 1, 2, 3, 4];
        let durs: Vec<String> = ["temp", "durable", "durable", "temp", "temp"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            put::group_upload_indices_by_durability(&vals, 8, 1000, 8, &durs),
            vec![vec![0], vec![1, 2], vec![3, 4]]
        );
    }

    #[tokio::test]
    async fn rdma_put_durability_by_class_routes_to_temp_bucket_and_counts() {
        let pattern = put_pattern();
        let (url, seen, _parts) = spawn_mpu_s3(200, MockPart::RdmaOk, MockComplete::Ok).await;
        let mut cfg = cfg_with_rdma(1000, 100);
        cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(
            cfg,
            url,
            1,
            &mut buf,
            Some(Arc::new(crate::rdma::SimulatedRdmaTransport::new())),
        );
        buf.copy_from_slice(&pattern);
        attach_granted_kvcat(&inner, 1).await;
        let keys = vec![offload_key(127)];
        let kid = key_id_string(&keys[0]).unwrap();
        let job = make_put_job_classes(&inner, keys, &["session"]);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 8);
        assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 8);
        assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.put_durable_objects.load(Ordering::Relaxed), 0);
        assert_eq!(inner.stats_map().get("put_physical_wa"), Some(&1.0));
        {
            let ctrl = inner.control.lock().unwrap();
            assert_eq!(ctrl.pending_publishes.len(), 1);
            assert_eq!(ctrl.pending_publishes[0].1.key, kid);
            assert_eq!(ctrl.pending_publishes[0].1.durability, "temp");
        }
        let recs = seen.lock().unwrap();
        assert_eq!(recs.len(), 3);
        for rec in recs.iter() {
            assert!(rec.path.starts_with("/kv-temp-bucket/"), "{}", rec.path);
        }
    }

    #[tokio::test]
    async fn advisory_claim_failure_with_segment_discard_counts_orphan_and_deletes_segment() {
        let (kv_url, _kv_seen) = spawn_http_server(|req| {
            if req.path.ends_with("/claim") {
                (500, b"{}".to_vec())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let (s3_url, seen) = spawn_full_http_server(|req| {
            if req.method == "PUT" {
                FullResp::new(200)
            } else if req.method == "POST" && req.path.contains("delete=") {
                FullResp::new(200).body(b"<DeleteResult></DeleteResult>".to_vec())
            } else {
                FullResp::new(404).body(b"{}".to_vec())
            }
        })
        .await;
        let mut cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        cfg["write_policy"]["claim_mode"] = json!("advisory");
        let (_engine, inner, _buf) = put_test_engine(cfg, Some(&kv_url), &s3_url, 2);
        let comp = tokio::time::timeout(
            Duration::from_secs(2),
            put::run_put_job(
                inner.clone(),
                make_put_job(&inner, vec![offload_key(128), offload_key(129)]),
            ),
        )
        .await
        .unwrap();
        assert_eq!(comp.failures, vec![FAIL_SKIPPED, FAIL_SKIPPED]);
        assert_eq!(comp.bytes, 0);
        assert!(inner.control.lock().unwrap().pending_publishes.is_empty());
        assert_eq!(inner.metrics.put_seg_objects.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.put_seg_chunks.load(Ordering::Relaxed), 2);
        assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 16);
        assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 16);
        assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 16);
        assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 2);
        let recs = seen.lock().unwrap();
        let deletes: Vec<&FullReq> = recs
            .iter()
            .filter(|r| r.method == "POST" && r.path.contains("delete="))
            .collect();
        assert_eq!(deletes.len(), 1);
        let body = String::from_utf8_lossy(&deletes[0].body);
        assert!(body.contains("<Key>seg/"), "{body}");
    }

    #[tokio::test]
    async fn advisory_discard_cleans_unshared_segment_but_keeps_shared_segment() {
        // Two 2-key segments: keys [0,1] granted (retained), keys [2,3] busy
        // (discarded) -> only the discarded segment is deleted.
        let (kv_url, _kv_seen) = spawn_http_server(|req| {
            if req.path.ends_with("/claim") {
                (
                    200,
                    br#"{"results":["granted","granted","busy","busy"]}"#.to_vec(),
                )
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let (s3_url, seen) = spawn_full_http_server(|req| {
            if req.method == "PUT" {
                FullResp::new(200)
            } else if req.method == "POST" && req.path.contains("delete=") {
                FullResp::new(200).body(b"<DeleteResult></DeleteResult>".to_vec())
            } else {
                FullResp::new(404).body(b"{}".to_vec())
            }
        })
        .await;
        let mut cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        cfg["write_policy"]["claim_mode"] = json!("advisory");
        let (_engine, inner, _buf) = put_test_engine(cfg, Some(&kv_url), &s3_url, 4);
        let keys = vec![
            offload_key(130),
            offload_key(131),
            offload_key(132),
            offload_key(133),
        ];
        let comp = tokio::time::timeout(
            Duration::from_secs(2),
            put::run_put_job(inner.clone(), make_put_job(&inner, keys)),
        )
        .await
        .unwrap();
        assert_eq!(
            comp.failures,
            vec![FAIL_OK, FAIL_OK, FAIL_SKIPPED, FAIL_SKIPPED]
        );
        assert_eq!(comp.bytes, 16);
        assert_eq!(inner.metrics.put_seg_objects.load(Ordering::Relaxed), 2);
        assert_eq!(inner.metrics.put_seg_chunks.load(Ordering::Relaxed), 4);
        assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 2);
        assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 32);
        assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 32);
        assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 16);
        assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 4);
        let kept_segs: std::collections::HashSet<String> = {
            let ctrl = inner.control.lock().unwrap();
            assert_eq!(ctrl.pending_publishes.len(), 2);
            ctrl.pending_publishes
                .iter()
                .map(|(_, p)| p.seg.clone())
                .collect()
        };
        assert_eq!(kept_segs.len(), 1);
        let kept_seg = kept_segs.into_iter().next().unwrap();
        {
            let recs = seen.lock().unwrap();
            let put_segs: Vec<String> = recs
                .iter()
                .filter(|r| r.method == "PUT" && r.path.contains("/seg/"))
                .map(|r| r.path.trim_start_matches("/kv-test-bucket/").to_string())
                .collect();
            assert_eq!(put_segs.len(), 2);
            let discarded_seg = put_segs
                .iter()
                .find(|s| **s != kept_seg)
                .expect("discarded segment")
                .clone();
            let deletes: Vec<&FullReq> = recs
                .iter()
                .filter(|r| r.method == "POST" && r.path.contains("delete="))
                .collect();
            assert_eq!(deletes.len(), 1);
            let body = String::from_utf8_lossy(&deletes[0].body);
            assert!(body.contains(&discarded_seg), "{body}");
            assert!(!body.contains(&kept_seg), "{body}");
        }

        // Shared segment: two keys in one segment, one granted and one busy;
        // the retained key keeps the segment alive and no delete is issued.
        let (kv_url2, _kv_seen2) = spawn_http_server(|req| {
            if req.path.ends_with("/claim") {
                (200, br#"{"results":["granted","busy"]}"#.to_vec())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let (s3_url2, seen2) = spawn_full_http_server(|req| {
            if req.method == "PUT" {
                FullResp::new(200)
            } else if req.method == "POST" && req.path.contains("delete=") {
                FullResp::new(200).body(b"<DeleteResult></DeleteResult>".to_vec())
            } else {
                FullResp::new(404).body(b"{}".to_vec())
            }
        })
        .await;
        let mut cfg2 = set_segment_io(base_cfg(), 4, 268_435_456, 4);
        cfg2["write_policy"]["claim_mode"] = json!("advisory");
        let (_engine2, inner2, _buf2) = put_test_engine(cfg2, Some(&kv_url2), &s3_url2, 2);
        let comp2 = tokio::time::timeout(
            Duration::from_secs(2),
            put::run_put_job(
                inner2.clone(),
                make_put_job(&inner2, vec![offload_key(134), offload_key(135)]),
            ),
        )
        .await
        .unwrap();
        assert_eq!(comp2.failures, vec![FAIL_OK, FAIL_SKIPPED]);
        assert_eq!(inner2.metrics.put_seg_objects.load(Ordering::Relaxed), 1);
        assert_eq!(inner2.metrics.bytes_put.load(Ordering::Relaxed), 16);
        assert_eq!(inner2.metrics.put_orphan_bytes.load(Ordering::Relaxed), 8);
        assert_eq!(inner2.control.lock().unwrap().pending_publishes.len(), 1);
        let recs2 = seen2.lock().unwrap();
        assert_eq!(
            recs2
                .iter()
                .filter(|r| r.method == "POST" && r.path.contains("delete="))
                .count(),
            0
        );
    }

    #[tokio::test]
    async fn put_stale_ns_publish_drop_counts_orphan_bytes() {
        for advisory in [false, true] {
            let (kv_url, _kv_seen) = spawn_http_server(|req| {
                if req.path.ends_with("/claim") {
                    (200, br#"{"results":["granted"]}"#.to_vec())
                } else {
                    (404, b"{}".to_vec())
                }
            })
            .await;
            let (s3_url, _seen) = spawn_full_http_server(|req| {
                if req.method == "PUT" {
                    FullResp::new(200)
                } else {
                    FullResp::new(404).body(b"{}".to_vec())
                }
            })
            .await;
            let mut cfg = base_cfg();
            if advisory {
                cfg["write_policy"]["claim_mode"] = json!("advisory");
            }
            let (_engine, inner, _buf) = put_test_engine(cfg, Some(&kv_url), &s3_url, 1);
            let mut job = make_put_job(&inner, vec![offload_key(136)]);
            job.ns_id = "stale-ns".into();
            let comp = put::run_put_job(inner.clone(), job).await;
            assert_eq!(comp.failures, vec![FAIL_OK]);
            assert_eq!(comp.bytes, 8);
            assert!(inner.control.lock().unwrap().pending_publishes.is_empty());
            assert_eq!(inner.metrics.dropped_publishes.load(Ordering::Relaxed), 1);
            assert_eq!(
                inner
                    .metrics
                    .dropped_publishes_stale_ns
                    .load(Ordering::Relaxed),
                1
            );
            assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 8);
            assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 1);
            assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 8);
        }
    }

    #[tokio::test]
    async fn flush_publish_requeue_queue_full_counts_orphan_bytes() {
        let entered = Arc::new(AtomicBool::new(false));
        let entered_srv = entered.clone();
        let (kv_url, _seen) = spawn_full_http_server(move |req| {
            if req.path.ends_with("/publish") {
                entered_srv.store(true, Ordering::SeqCst);
                FullResp::new(500).delay(Duration::from_millis(100))
            } else {
                FullResp::new(404).body(b"{}".to_vec())
            }
        })
        .await;
        let engine = make_engine();
        let inner = engine.inner.clone();
        inner.control.lock().unwrap().kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
        let ns_now = inner.current_ns_id();
        let mk = |key: String| ObjMeta {
            key,
            len: 8,
            pos: 0,
            parent: "-".into(),
            class: "auto".into(),
            xxh3: "00".into(),
            durability: String::new(),
            seg: String::new(),
            seg_off: 0,
            mac: String::new(),
        };
        let initial: Vec<ObjMeta> = (0..PENDING_PUBLISHES_CAP)
            .map(|i| mk(format!("old{i}")))
            .collect();
        inner.enqueue_publishes(&ns_now, initial);
        let flush_inner = inner.clone();
        let handle = tokio::spawn(async move { flush_pending_publishes(&flush_inner).await });
        for _ in 0..200 {
            if entered.load(Ordering::SeqCst) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(
            entered.load(Ordering::SeqCst),
            "publish request not started"
        );
        // Publish batch (500) was removed from the queue; add 500 new entries
        // to fill the freed slots before the failed batch is requeued.
        let newer: Vec<ObjMeta> = (0..PUBLISH_BATCH_MAX_OBJS)
            .map(|i| mk(format!("new{i}")))
            .collect();
        inner.enqueue_publishes(&ns_now, newer);
        assert_eq!(
            inner.control.lock().unwrap().pending_publishes.len(),
            PENDING_PUBLISHES_CAP
        );
        let ok = handle.await.unwrap();
        assert!(!ok);
        assert_eq!(
            inner.metrics.dropped_publishes.load(Ordering::Relaxed),
            PUBLISH_BATCH_MAX_OBJS as u64
        );
        assert_eq!(
            inner
                .metrics
                .dropped_publishes_queue_full
                .load(Ordering::Relaxed),
            PUBLISH_BATCH_MAX_OBJS as u64
        );
        assert_eq!(
            inner.metrics.put_orphan_bytes.load(Ordering::Relaxed),
            (PUBLISH_BATCH_MAX_OBJS * 8) as u64
        );
        assert_eq!(
            inner.control.lock().unwrap().pending_publishes.len(),
            PENDING_PUBLISHES_CAP
        );
    }

    #[test]
    fn dp01_classify_matches_contract_table() {
        use Outcome::*;
        let l = JobKind::Load;
        let s = JobKind::Store;
        assert_eq!(classify(l, &[], false, None), Ok);
        assert_eq!(classify(l, &[FAIL_OK, FAIL_OK], false, None), Ok);
        assert_eq!(
            classify(l, &[FAIL_OK, FAIL_NOT_FOUND, FAIL_CANCELLED], true, None),
            TransferTimeout
        );
        assert_eq!(
            classify(l, &[FAIL_OK, FAIL_NOT_FOUND, FAIL_CANCELLED], false, None),
            Partial
        );
        assert_eq!(
            classify(l, &[FAIL_CANCELLED, FAIL_CANCELLED], false, None),
            Cancelled
        );
        assert_eq!(
            classify(l, &[FAIL_NOT_FOUND, FAIL_CORRUPT], false, None),
            Error
        );
        assert_eq!(
            classify(l, &[FAIL_SKIPPED, FAIL_SKIPPED], false, None),
            Error
        );
        assert_eq!(
            classify(l, &[FAIL_CANCELLED], false, Some(Outcome::Stopped)),
            Stopped
        );
        assert_eq!(
            classify(s, &[FAIL_OK, FAIL_CANCELLED], false, None),
            Partial
        );
        assert_eq!(
            classify(s, &[FAIL_NOT_FOUND, FAIL_CANCELLED], false, None),
            Error
        );
        assert_eq!(
            classify(s, &[FAIL_CANCELLED, FAIL_CANCELLED], false, None),
            Cancelled
        );
        assert_eq!(
            classify(s, &[FAIL_SKIPPED, FAIL_SKIPPED], false, None),
            Skipped
        );
        assert_eq!(
            classify(s, &[FAIL_SKIPPED, FAIL_CANCELLED], false, None),
            Cancelled
        );
        for o in [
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
        ] {
            assert!(!o.as_str().is_empty());
        }
    }

    #[test]
    fn dp01_complete_fills_timing_and_outcome() {
        let submitted = Instant::now() - Duration::from_millis(60);
        let started = submitted + Duration::from_millis(20);
        let c = complete(
            JobKind::Load,
            11,
            submitted,
            Some(started),
            vec![true, false],
            vec![FAIL_OK, FAIL_NOT_FOUND],
            8,
            false,
            None,
            7,
        );
        assert_eq!(c.job_id, 11);
        assert_eq!(c.outcome, Outcome::Partial);
        assert_eq!(c.retries, 0);
        assert_eq!(c.release_token, 7);
        assert!(
            c.queue_seconds > 0.015 && c.queue_seconds < 0.08,
            "q={}",
            c.queue_seconds
        );
        assert!(c.service_seconds > 0.0);
        assert!(c.seconds >= c.service_seconds);
        assert!((c.finished_at - mono_finished_at()).abs() < 5.0);

        let queued = complete(
            JobKind::Store,
            12,
            submitted,
            None,
            vec![false],
            vec![FAIL_CANCELLED],
            0,
            false,
            Some(Outcome::QueueExpired),
            0,
        );
        assert_eq!(queued.outcome, Outcome::QueueExpired);
        assert_eq!(queued.service_seconds, 0.0);
        assert!((queued.queue_seconds - queued.seconds).abs() < 1e-6);
    }

    #[test]
    fn dp01_mono_finished_at_is_absolute_monotonic_clock() {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: valid out pointer, CLOCK_MONOTONIC always exists on Linux.
        unsafe {
            libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
        }
        let expect = ts.tv_sec as f64 + ts.tv_nsec as f64 * 1e-9;
        let got = mono_finished_at();
        assert!((got - expect).abs() < 1.0, "got={got} expect={expect}");
    }

    #[test]
    fn dp01_version_is_exported() {
        assert_eq!(__version__(), env!("CARGO_PKG_VERSION"));
        assert!(!__version__().is_empty());
    }

    #[test]
    fn dp02_frontier_dedups_requests_receipts_and_ignores_bad_keys() {
        let engine = make_engine();
        let inner = engine.inner.clone();
        let k = offload_key(5);
        assert_eq!(inner.note_frontier_raw(&k, "req-a"), 1);
        assert_eq!(inner.note_frontier_raw(&k, "req-a"), 1);
        assert_eq!(inner.note_frontier_raw(&k, "req-b"), 2);
        assert_eq!(engine.frontier_count(&k), 2);

        let k2 = offload_key(6);
        let kid2 = key_id_string(&k2).unwrap();
        inner.enqueue_frontier_count(kid2, 2);
        assert_eq!(engine.frontier_count(&k2), 2);

        assert_eq!(inner.note_frontier_raw(&[1, 2, 3], "req"), 0);
        assert_eq!(engine.frontier_count(&[1, 2, 3]), 0);
        assert!(
            inner
                .stats_map()
                .get("frontier_len")
                .copied()
                .unwrap_or(0.0)
                >= 2.0
        );

        inner.frontier.clear(&inner.metrics);
        assert_eq!(engine.frontier_count(&k), 0);
        assert_eq!(inner.frontier.len(), 0);
    }

    #[test]
    fn dp02_note_put_breaker_sampling_and_write_rows() {
        let engine = make_engine();
        let inner = engine.inner.clone();
        note_put(&inner, FAIL_SKIPPED, 3, 0.0);
        assert_eq!(inner.metrics.write_rows_busy.load(Ordering::Relaxed), 0);
        note_put(&inner, FAIL_CANCELLED, 2, 0.0);
        note_put(&inner, FAIL_CONFIG, 1, 0.0);
        let now_s = mono_now_ms() as f64 / 1000.0;
        let (samples, errors) = inner.write_breaker.lock().unwrap().window_counts(now_s);
        assert_eq!((samples, errors), (0, 0));
        assert_eq!(
            inner.metrics.write_rows_cancelled.load(Ordering::Relaxed),
            2
        );
        assert_eq!(inner.metrics.write_rows_error.load(Ordering::Relaxed), 1);

        note_put(&inner, FAIL_TRANSIENT, 1, 0.01);
        note_put(&inner, FAIL_OK, 1, 0.01);
        let (samples, errors) = inner.write_breaker.lock().unwrap().window_counts(now_s);
        assert_eq!((samples, errors), (2, 1));
        assert_eq!(inner.metrics.write_rows_written.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.write_rows_error.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn dp02_probe_key_uses_authorized_prefix_and_inst16() {
        let engine = make_engine();
        let inner = engine.inner.clone();
        let i16 = inst16("inst-1");
        assert_eq!(i16.len(), 16);
        assert_eq!(probe_key(&inner), format!("kv/_kvs3_probe/{i16}"));
        assert!(probe_key(&inner).starts_with("kv/"));
    }

    #[test]
    fn av01_register_409_sets_bits_and_200_preserves_other_reasons() {
        let engine = make_engine();
        let inner = engine.inner.clone();
        inner.set_block_bit(BLOCK_NONE_HASH, true);
        inner.set_block_bit(BLOCK_WEIGHTS_UNVERIFIED, true);
        let ns = inner.ns.read().unwrap().clone();
        let rej = RegisterResponse {
            status: "mismatch".into(),
            fields: vec!["bucket".into(), "ns_id".into()],
            ..Default::default()
        };
        handle_register_409(&inner, &ns, &rej);
        let b = inner.block.load(Ordering::Relaxed);
        assert_ne!(b & BLOCK_BUCKET, 0);
        assert_ne!(b & BLOCK_DESCRIPTOR, 0);
        assert_eq!(
            inner.metrics.register_rejected_snapshot().get("bucket"),
            Some(&1)
        );
        assert_eq!(
            inner.metrics.register_rejected_snapshot().get("ns_id"),
            Some(&1)
        );
        let stats = inner.stats_map();
        assert_eq!(stats.get("register_rejected_total:bucket"), Some(&1.0));

        // 200 clears descriptor/bucket/duplicate only.
        let ok = RegisterResponse {
            status: "ok".into(),
            ..Default::default()
        };
        handle_register_ok(&inner, &ok);
        let b = inner.block.load(Ordering::Relaxed);
        assert_eq!(b & (BLOCK_DESCRIPTOR | BLOCK_BUCKET | BLOCK_DUPLICATE), 0);
        assert_ne!(b & BLOCK_NONE_HASH, 0);
        assert_ne!(b & BLOCK_WEIGHTS_UNVERIFIED, 0);
    }

    #[test]
    fn av01_authority_temp_bucket_sets_write_block_and_recovers() {
        let engine = make_engine();
        let inner = engine.inner.clone();
        inner.ready.store(true, Ordering::SeqCst);
        let before = inner.metrics.config_error_count();
        let resp = RegisterResponse {
            status: "ok".into(),
            authority: Some(Authority {
                bucket: "kv-test-bucket".into(),
                temp_bucket: "other-temp".into(),
                meta_bucket: "other-meta".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        handle_register_ok(&inner, &resp);
        assert_ne!(
            inner.write_block.load(Ordering::Relaxed) & WRITE_BLOCK_TEMP_BUCKET,
            0
        );
        assert_eq!(inner.metrics.config_error_count(), before + 1);
        assert!(!inner.write_gate_ready());
        assert!(inner.is_read_ready());

        // Matching authority (empty temp_bucket == main bucket) clears it.
        let resp2 = RegisterResponse {
            status: "ok".into(),
            authority: Some(Authority {
                bucket: "kv-test-bucket".into(),
                temp_bucket: String::new(),
                meta_bucket: "kvcat-meta".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        handle_register_ok(&inner, &resp2);
        assert_eq!(
            inner.write_block.load(Ordering::Relaxed) & WRITE_BLOCK_TEMP_BUCKET,
            0
        );
        assert!(inner.write_gate_ready());
    }

    #[test]
    fn cs01_none_hash_clear_preserves_other_block_bits() {
        let engine = make_engine();
        let inner = engine.inner.clone();
        inner.ready.store(true, Ordering::SeqCst);
        engine.verify_nonehash(b"seed-one");
        engine.verify_nonehash(b"seed-two");
        assert_ne!(inner.block.load(Ordering::Relaxed) & BLOCK_NONE_HASH, 0);
        assert!(!inner.set_block_bit(BLOCK_WEIGHTS_MISMATCH, true));
        assert!(!inner.is_read_ready());
        // Matching fingerprint clears only NONE_HASH.
        engine.verify_nonehash(b"seed-one");
        assert_eq!(inner.block.load(Ordering::Relaxed), BLOCK_WEIGHTS_MISMATCH);
        assert!(!inner.is_read_ready());
        assert!(inner.set_block_bit(BLOCK_WEIGHTS_MISMATCH, false));
        assert_eq!(inner.block.load(Ordering::Relaxed), 0);
        assert!(inner.is_read_ready());
    }
}
