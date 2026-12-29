use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use kvs3_common::key::deletable_meta_key;
use kvs3_common::ns::Descriptor;
use kvs3_common::proto::{Delta, Snapshot};
use kvs3_common::s3::{CallOpts, GetObject, ListResult, ObjectStore, StoreError};
use serde::{Deserialize, Serialize};

use crate::deleter::{delete_checked, KeyOutcome};
use crate::state::{real_now_ms, Claim, Frontier, KvcatState, NsState, Obj};

/// Upper bounds for an incremental WAL object. Exceeding either falls back to
/// a full state-latest persist so the WAL never grows unbounded.
const WAL_MAX_BYTES: usize = 32 * 1024 * 1024;
const WAL_MAX_OPS: usize = 200_000;

/// CP-02 v1 state limits and stream buffer.
pub const STATE_READ_MAX: usize = 1024 * 1024 * 1024;
const STATE_WARN_BYTES: usize = 48 * 1024 * 1024;
const STATE_WRITE_MAX: usize = 960 * 1024 * 1024;
const STATE_LOG_MAX_KEYS: usize = 8_000;

pub fn snap_key(bucket: &str, ns: &str) -> String {
    format!("kvcat-meta/{bucket}/{ns}/snap-latest")
}

pub fn state_key(bucket: &str, ns: &str) -> String {
    format!("kvcat-meta/{bucket}/{ns}/state-latest.zst")
}

/// Legacy single-object WAL key (pre-segment format). Read-only compatibility:
/// new incremental writes always go to `wal/` segments, and a full persist
/// deletes this key. It is only replayed when no `wal/` segments exist.
pub fn wal_key(bucket: &str, ns: &str) -> String {
    format!("kvcat-meta/{bucket}/{ns}/wal-latest.zst")
}

/// Prefix under which append-only WAL segment objects are stored.
pub fn wal_prefix(bucket: &str, ns: &str) -> String {
    format!("kvcat-meta/{bucket}/{ns}/wal/")
}

/// Append-only WAL segment key:
/// `kvcat-meta/{bucket}/{ns}/wal/{state_id}-{first_seq}-{last_seq}.zst`
///
/// `state_id` is the decimal `NsState::state_id` incarnation, and
/// `first_seq`/`last_seq` are the inclusive delta seq range carried by the
/// segment. The body is zstd-compressed JSON of `PersistedWal` with
/// `base_seq = first_seq - 1`. Loading parses the seq range from the key and
/// sorts numerically, so keys do not rely on lexicographic ordering.
pub fn wal_segment_key(
    bucket: &str,
    ns: &str,
    state_id: u64,
    first_seq: u64,
    last_seq: u64,
) -> String {
    format!(
        "{}{state_id}-{first_seq}-{last_seq}.zst",
        wal_prefix(bucket, ns)
    )
}

/// Parse `(state_id, first_seq, last_seq)` from a segment key under `wal/`.
pub fn parse_wal_segment_key(bucket: &str, ns: &str, key: &str) -> Option<(u64, u64, u64)> {
    let prefix = wal_prefix(bucket, ns);
    let rest = key.strip_prefix(&prefix)?;
    let stem = rest.strip_suffix(".zst")?;
    if stem.is_empty() || stem.contains('/') {
        return None;
    }
    let mut parts = stem.rsplitn(3, '-');
    let last_seq = parts.next()?.parse::<u64>().ok()?;
    let first_seq = parts.next()?.parse::<u64>().ok()?;
    let state_id = parts.next()?.parse::<u64>().ok()?;
    if first_seq == 0 || last_seq < first_seq {
        return None;
    }
    Some((state_id, first_seq, last_seq))
}

pub fn legacy_snap_key(ns: &str) -> String {
    format!("kvcat-meta/{ns}/snap-latest")
}

pub fn legacy_state_key(ns: &str) -> String {
    format!("kvcat-meta/{ns}/state-latest.zst")
}

fn opts_for_bytes(bytes: usize, max_body: usize) -> CallOpts {
    let secs = 10.0 + bytes as f64 / 50_000_000.0;
    CallOpts {
        max_body,
        timeout: Some(Duration::from_secs_f64(secs)),
    }
}

async fn timed_get(
    state: &KvcatState,
    store: &Arc<dyn ObjectStore>,
    bucket: &str,
    key: &str,
) -> Result<GetObject, StoreError> {
    state.s3_timeout(store.get(bucket, key)).await
}

async fn timed_get_state(
    state: &KvcatState,
    store: &Arc<dyn ObjectStore>,
    bucket: &str,
    key: &str,
) -> Result<GetObject, StoreError> {
    let opts = CallOpts {
        max_body: STATE_READ_MAX,
        timeout: Some(Duration::from_secs(60)),
    };
    state.s3_timeout(store.get_opts(bucket, key, &opts)).await
}

async fn timed_list(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    prefix: &str,
    token: Option<&str>,
    timeout_ms: u64,
) -> Result<ListResult, StoreError> {
    let ms = timeout_ms.max(1);
    match tokio::time::timeout(
        Duration::from_millis(ms),
        store.list(meta_bucket, Some(prefix), Some(1000), token),
    )
    .await
    {
        Ok(r) => r,
        Err(_) => Err(StoreError::Timeout(format!(
            "kvcat list timeout after {ms}ms"
        ))),
    }
}

/// Persisted view of NsState: only the fields that round-trip through
/// load_state, omitting the large #[serde(skip)] derived indexes
/// (present_keys / leaf_index / due_index) and avoiding a full NsState clone.
#[derive(Serialize)]
pub struct PersistedNsState<O = HashMap<String, Obj>, C = HashMap<String, u32>> {
    pub objs: O,
    pub child_count: C,
    pub claims: HashMap<String, Claim>,
    pub frontier: HashMap<String, Frontier>,
    pub log: VecDeque<Delta>,
    pub descriptor: Option<Descriptor>,
    pub snapshot: Option<Snapshot>,
    pub state_id: u64,
    pub seq: u64,
    pub last_snapshot_adds: u64,
    pub read_enabled: bool,
    pub write_enabled: bool,
    pub last_active_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<String>,
}

/// Incremental WAL payload: all deltas with `seq > base_seq`, where
/// `base_seq` is the seq of state-latest on disk. `base_state_id` ties the
/// WAL to the exact NsState incarnation that produced the base state so a
/// stale WAL from a reclaimed namespace is ignored instead of replayed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedWal {
    pub base_seq: u64,
    #[serde(default)]
    pub base_state_id: u64,
    #[serde(default)]
    pub deltas: Vec<Delta>,
}

pub fn encode_zstd_json<T: Serialize>(v: &T) -> Result<Vec<u8>, String> {
    let mut enc = zstd::stream::Encoder::new(Vec::new(), 3).map_err(|e| e.to_string())?;
    serde_json::to_writer(&mut enc, v).map_err(|e| e.to_string())?;
    enc.finish().map_err(|e| e.to_string())
}

pub fn decode_wal_bytes(body: &[u8], ns: &str) -> Option<PersistedWal> {
    let raw = match zstd::stream::decode_all(body) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("kvs3-kvcat warning: WAL decode for ns {ns} failed: {e}; ignoring WAL");
            return None;
        }
    };
    match serde_json::from_slice(&raw) {
        Ok(w) => Some(w),
        Err(e) => {
            eprintln!("kvs3-kvcat warning: WAL parse for ns {ns} failed: {e}; ignoring WAL");
            None
        }
    }
}

/// Replay a WAL onto a loaded base NsState. Validation happens before any
/// mutation so an invalid WAL leaves the base state untouched.
///
/// - `base_seq` must equal the base state seq and `base_state_id` (when
///   present) must match the state incarnation.
/// - Delta seqs must be strictly contiguous starting at `base_seq + 1`.
/// - Adds/rems are applied without emitting new deltas or bumping seq per
///   operation; the final seq is the last replayed delta seq.
///
/// Returns the resulting seq.
pub fn apply_wal_to_ns(
    ns_state: &mut NsState,
    wal: &PersistedWal,
    now_ms: u64,
) -> Result<u64, String> {
    if wal.base_seq != ns_state.seq {
        return Err(format!(
            "wal base_seq {} != state seq {}",
            wal.base_seq, ns_state.seq
        ));
    }
    if wal.base_state_id != 0 && wal.base_state_id != ns_state.state_id {
        return Err(format!(
            "wal base_state_id {} != state state_id {}",
            wal.base_state_id, ns_state.state_id
        ));
    }
    if wal.deltas.is_empty() {
        return Ok(ns_state.seq);
    }
    let mut expected = wal.base_seq;
    for d in &wal.deltas {
        if expected == u64::MAX || d.seq != expected + 1 {
            return Err(format!(
                "wal delta seq {} is not contiguous after {}",
                d.seq, expected
            ));
        }
        expected = d.seq;
    }
    for d in &wal.deltas {
        for m in &d.adds {
            ns_state.replay_add_present(m, now_ms);
        }
        for k in &d.removes {
            ns_state.replay_remove(k, now_ms);
        }
        ns_state.seq = d.seq;
        ns_state.replay_log_delta(d.clone());
    }
    // The persisted snapshot/filter (if any) described the base state only.
    ns_state.snapshot = None;
    ns_state.filter = None;
    // Indexes are maintained incrementally by replay_add_present/replay_remove;
    // no O(N) rebuild per WAL segment (CP-02 design 8).
    Ok(expected)
}

fn debug_verify_indexes(st: &mut NsState) {
    #[cfg(debug_assertions)]
    {
        let mut copy = NsState {
            objs: st.objs.clone(),
            ..NsState::default()
        };
        copy.seq = st.seq;
        copy.state_id = st.state_id;
        copy.rebuild_indexes();
        debug_assert_eq!(copy.present_count, st.present_count);
        debug_assert_eq!(copy.tomb_count, st.tomb_count);
        debug_assert_eq!(copy.present_keys, st.present_keys);
        debug_assert_eq!(copy.child_count, st.child_count);
        debug_assert_eq!(copy.seg_refs, st.seg_refs);
        debug_assert_eq!(copy.present_bytes, st.present_bytes);
        debug_assert_eq!(copy.tomb_bytes, st.tomb_bytes);
    }
    let _ = st;
}

fn recent_log(log: &VecDeque<Delta>, max_changes: usize) -> VecDeque<Delta> {
    let mut out = VecDeque::new();
    let mut total = 0usize;
    for d in log.iter().rev() {
        let c = d.adds.len() + d.removes.len();
        if !out.is_empty() && total + c > max_changes {
            break;
        }
        total = total.saturating_add(c);
        out.push_front(d.clone());
        if total >= max_changes {
            break;
        }
    }
    out
}

impl PersistedNsState {
    /// Slim v1 state (CP-02 design 1): claims/frontier/child_count and
    /// snapshot are always written empty/null (fields kept for HEAD), and
    /// only the last 8,000 key changes are kept in the log.
    pub fn from_ns(st: &NsState) -> Self {
        Self {
            objs: st.objs.clone(),
            child_count: HashMap::new(),
            claims: HashMap::new(),
            frontier: HashMap::new(),
            log: recent_log(&st.log, STATE_LOG_MAX_KEYS),
            descriptor: st.descriptor.clone(),
            snapshot: None,
            state_id: st.state_id,
            seq: st.seq,
            last_snapshot_adds: 0,
            read_enabled: st.read_enabled,
            write_enabled: st.write_enabled,
            last_active_ms: st.last_active_ms,
            truncated: st.truncated.clone(),
        }
    }
}

pub async fn persist_snapshot(state: &KvcatState, ns: &str, now_ms: u64) -> Result<(), String> {
    if state.ns_persist_failed(ns) {
        return Err(format!(
            "ns {ns} failed to load; refusing to overwrite persisted state"
        ));
    }
    let store = state.store.clone().ok_or("no object store")?;
    state.ensure_ns(ns);
    let seq = {
        let map = state.namespaces.read().unwrap();
        map.get(ns).map(|st| st.seq).unwrap_or(0)
    };
    if state.persisted_snapshot_seq(ns) == Some(seq) {
        return Ok(());
    }
    let (body, built_seq) = state.snapshot_binary_with_seq(ns, now_ms).await?;
    if state.persisted_snapshot_seq(ns) == Some(built_seq) {
        return Ok(());
    }
    let opts = opts_for_bytes(body.len(), STATE_READ_MAX);
    let resp = match state
        .s3_timeout(store.put_opts(
            &state.cfg.kvcat_meta_bucket,
            &snap_key(&state.cfg.s3_bucket, ns),
            &body,
            &Default::default(),
            &opts,
        ))
        .await
    {
        Ok(r) => r,
        Err(e) => {
            state.metrics.persist_inc("snapshot", "error");
            return Err(e.to_string());
        }
    };
    if resp.status != 200 {
        state.metrics.persist_inc("snapshot", "error");
        return Err(format!("snapshot put status {}", resp.status));
    }
    state.metrics.persist_inc("snapshot", "ok");
    state
        .metrics
        .snapshot_bytes_written_total
        .fetch_add(body.len() as u64, std::sync::atomic::Ordering::Relaxed);
    state.mark_snapshot_persisted(ns, built_seq);
    Ok(())
}

pub async fn persist_state(state: &KvcatState, ns: &str) -> Result<(), String> {
    let _guard = state.persist_lock.lock().await;
    persist_state_inner(state, ns).await
}

/// Build the snapshot and write both snapshot and v1 state for one namespace
/// under the persistence lock (used by truncated boot recovery).
pub async fn persist_ns_full(state: &KvcatState, ns: &str, now_ms: u64) -> Result<(), String> {
    let _guard = state.persist_lock.lock().await;
    persist_snapshot(state, ns, now_ms).await?;
    persist_state_inner(state, ns).await
}

/// Best-effort removal of all WAL objects for a namespace: every segment under
/// `wal/` plus the legacy `wal-latest.zst` key. Called while `persist_lock`
/// is held after a full state-latest PUT so no new segment can be written
/// concurrently. LIST/delete failures are only logged: state-latest is already
/// durable at a seq >= every stale segment, and the loader ignores stale or
/// state_id-mismatched segments. A later full persist retries the cleanup.
async fn cleanup_wal_objects(state: &KvcatState, store: &Arc<dyn ObjectStore>, ns: &str) {
    let meta_bucket = &state.cfg.kvcat_meta_bucket;
    let prefix = wal_prefix(&state.cfg.s3_bucket, ns);
    let timeout_ms = state.cfg.s3_timeout_ms.max(1);
    let current_state_id = state.namespaces.read().unwrap().get(ns).map(|s| s.state_id);
    let now = real_now_ms();
    const OLD_WAL_RETENTION_MS: u64 = 7 * 24 * 3600 * 1000;
    let mut keys: Vec<String> = Vec::new();
    let mut token: Option<String> = None;
    loop {
        match timed_list(store, meta_bucket, &prefix, token.as_deref(), timeout_ms).await {
            Ok(res) if res.status == 200 => {
                for e in res.keys {
                    if e.key.starts_with(&prefix) {
                        let keep = match parse_wal_segment_key(&state.cfg.s3_bucket, ns, &e.key) {
                            Some((sid, _, _)) => {
                                current_state_id != Some(sid)
                                    && !e
                                        .last_modified
                                        .map(|ts| now.saturating_sub(ts) >= OLD_WAL_RETENTION_MS)
                                        .unwrap_or(false)
                            }
                            None => false,
                        };
                        if !keep {
                            keys.push(e.key);
                        }
                    }
                }
                match res.next_token {
                    Some(t) => token = Some(t),
                    None => break,
                }
            }
            Ok(res) => {
                eprintln!(
                    "kvs3-kvcat warning: WAL cleanup list for ns {ns} status {}; leaving WAL objects for retry",
                    res.status
                );
                return;
            }
            Err(e) => {
                eprintln!(
                    "kvs3-kvcat warning: WAL cleanup list for ns {ns} failed: {e}; leaving WAL objects for retry"
                );
                return;
            }
        }
    }
    keys.push(wal_key(&state.cfg.s3_bucket, ns));
    keys.sort();
    keys.dedup();
    let _ = store;
    let _ = meta_bucket;
    let _ = timeout_ms;
    for chunk in keys.chunks(1000) {
        let mut dkeys = Vec::new();
        for k in chunk {
            match deletable_meta_key(&state.cfg.s3_bucket, ns, k) {
                Ok(dk) => dkeys.push(dk),
                Err(_) => {
                    state
                        .metrics
                        .delete_key_rejected_total
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
        }
        if dkeys.is_empty() {
            continue;
        }
        let outcomes = delete_checked(state, meta_bucket, &dkeys).await;
        let failed = outcomes
            .iter()
            .filter(|o| !matches!(o, KeyOutcome::Deleted | KeyOutcome::Missing))
            .count();
        if failed > 0 {
            eprintln!(
                "kvs3-kvcat warning: WAL cleanup delete for ns {ns} left {failed} object(s) for retry"
            );
        }
    }
}

/// Full state-latest persist (caller must hold `persist_lock`). After the
/// state PUT succeeds, all WAL segments and the legacy `wal-latest.zst` are
/// deleted (best-effort) so the new base state replaces the WAL.
async fn persist_state_inner(state: &KvcatState, ns: &str) -> Result<(), String> {
    if state.ns_persist_failed(ns) {
        return Err(format!(
            "ns {ns} failed to load; refusing to overwrite persisted state"
        ));
    }
    let store = state.store.clone().ok_or("no object store")?;
    let (seq, dirty_gen, view) = {
        let map = state.namespaces.read().unwrap();
        let st = map.get(ns).ok_or_else(|| format!("unknown ns {ns}"))?;
        if state.state_persisted_matches(ns, st.seq, st.meta_dirty_gen) {
            return Ok(());
        }
        (st.seq, st.meta_dirty_gen, PersistedNsState::from_ns(st))
    };
    let persist_started = std::time::Instant::now();
    // Encode off the async executor; only the compressed buffer and the JSON
    // view are held in that blocking task.
    let compressed = match tokio::task::spawn_blocking(move || encode_zstd_json(&view)).await {
        Ok(Ok(c)) => c,
        Ok(Err(e)) => {
            state.metrics.persist_inc("v1_state", "error");
            return Err(e);
        }
        Err(e) => {
            state.metrics.persist_inc("v1_state", "error");
            return Err(format!("state encode task: {e}"));
        }
    };
    if compressed.len() > STATE_WARN_BYTES {
        eprintln!(
            "v1_state_near_head_limit ns={ns} bytes={} limit={}",
            compressed.len(),
            STATE_WARN_BYTES
        );
    }
    if compressed.len() > STATE_WRITE_MAX {
        state.metrics.persist_inc("v1_state", "oversize");
        state.state_oversize.lock().unwrap().insert(ns.to_string());
        return Err(format!(
            "state for ns {ns} is {} bytes (over {} byte write limit); keeping previous state",
            compressed.len(),
            STATE_WRITE_MAX
        ));
    }
    let opts = opts_for_bytes(compressed.len(), STATE_READ_MAX);
    let resp = match state
        .s3_timeout(store.put_opts(
            &state.cfg.kvcat_meta_bucket,
            &state_key(&state.cfg.s3_bucket, ns),
            &compressed,
            &Default::default(),
            &opts,
        ))
        .await
    {
        Ok(r) => r,
        Err(e) => {
            state.metrics.persist_inc("v1_state", "error");
            return Err(e.to_string());
        }
    };
    if resp.status != 200 {
        state.metrics.persist_inc("v1_state", "error");
        return Err(format!("state put status {}", resp.status));
    }
    state.metrics.persist_inc("v1_state", "ok");
    state.state_oversize.lock().unwrap().remove(ns);
    state.metrics.state_bytes_written_total.fetch_add(
        compressed.len() as u64,
        std::sync::atomic::Ordering::Relaxed,
    );
    state.ns_stat(ns).state_bytes.store(
        compressed.len() as u64,
        std::sync::atomic::Ordering::Relaxed,
    );
    state.mark_state_persisted_with_generation(ns, seq, dirty_gen);
    let elapsed = persist_started.elapsed();
    let current_seq = state
        .namespaces
        .read()
        .unwrap()
        .get(ns)
        .map(|s| s.seq)
        .unwrap_or(seq);
    state.mark_persisted_clean(ns, seq, current_seq);
    state.set_full_persist_elapsed(ns, elapsed.as_millis() as u64);
    cleanup_wal_objects(state, &store, ns).await;
    state.mark_wal_cleared(ns);
    Ok(())
}

/// Full persist cycle: snapshot + state-latest per namespace, then clears any
/// WAL via `persist_state_inner`. Caller must hold `persist_lock` when
/// calling from the incremental path; this public entry takes it itself.
pub async fn persist_all(state: &KvcatState, now_ms: u64) -> Vec<String> {
    let _guard = state.persist_lock.lock().await;
    persist_all_locked(state, now_ms).await
}

async fn persist_all_locked(state: &KvcatState, now_ms: u64) -> Vec<String> {
    let namespaces: Vec<String> = state.namespaces.read().unwrap().keys().cloned().collect();
    let mut errors = Vec::new();
    let failed: Vec<String> = state
        .failed_namespaces
        .lock()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    for ns in namespaces {
        if state.ns_persist_failed(&ns) {
            errors.push(format!("skipping failed-load ns {ns}"));
            continue;
        }
        if let Err(e) = persist_snapshot(state, &ns, now_ms).await {
            errors.push(format!("snapshot {ns}: {e}"));
        }
        if let Err(e) = persist_state_inner(state, &ns).await {
            errors.push(format!("state {ns}: {e}"));
        }
    }
    for ns in failed {
        let msg = format!("skipping failed-load ns {ns}");
        if !errors.iter().any(|e| e == &msg) {
            errors.push(msg);
        }
    }
    errors
}

enum IncrementalPlan {
    Skip,
    Full,
    Wal {
        /// Segment base seq (`first_seq - 1`), i.e. the last seq already
        /// covered by state-latest or a prior WAL segment.
        base_seq: u64,
        first_seq: u64,
        last_seq: u64,
        state_id: u64,
        deltas: Vec<Delta>,
    },
}

/// Incremental persistence: append only the deltas produced since the last
/// persisted WAL segment (or state-latest) as one new numbered WAL segment
/// under `kvcat-meta/{bucket}/{ns}/wal/{state_id}-{first_seq}-{last_seq}.zst`.
/// Falls back to a full persist when there is no base state, the log was
/// trimmed past the needed seq, descriptor metadata changed (not carried by
/// WAL), or the cumulative delta bytes/ops since base exceed the limits.
pub async fn persist_incremental_all(state: &KvcatState, now_ms: u64) -> Vec<String> {
    let _guard = state.persist_lock.lock().await;
    let namespaces: Vec<String> = state.namespaces.read().unwrap().keys().cloned().collect();
    let mut errors = Vec::new();
    for ns in namespaces {
        if state.ns_persist_failed(&ns) {
            errors.push(format!("skipping failed-load ns {ns}"));
            continue;
        }
        if let Err(e) = persist_incremental_ns_locked(state, &ns, now_ms).await {
            errors.push(format!("wal/{ns}: {e}"));
        }
    }
    let failed: Vec<String> = state
        .failed_namespaces
        .lock()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    for ns in failed {
        let msg = format!("skipping failed-load ns {ns}");
        if !errors.iter().any(|e| e == &msg) {
            errors.push(msg);
        }
    }
    errors
}

async fn persist_incremental_ns_locked(
    state: &KvcatState,
    ns: &str,
    now_ms: u64,
) -> Result<(), String> {
    let store = state.store.clone().ok_or("no object store")?;
    let plan = {
        let map = state.namespaces.read().unwrap();
        let st = map.get(ns).ok_or_else(|| format!("unknown ns {ns}"))?;
        if state.state_persisted_matches(ns, st.seq, st.meta_dirty_gen) {
            IncrementalPlan::Skip
        } else {
            let base = state.persisted_state_seq(ns);
            let dirty_base = state.persisted_state_dirty_gen(ns);
            let oversize = state.state_oversize.lock().unwrap().contains(ns);
            let wal_covers =
                state.wal_is_present(ns) && state.persisted_wal_seq(ns) == Some(st.seq);
            if wal_covers && dirty_base == Some(st.meta_dirty_gen) {
                IncrementalPlan::Skip
            } else {
                match base {
                    None => IncrementalPlan::Full,
                    Some(base) => {
                        let wal_seq = state.persisted_wal_seq(ns).unwrap_or(base);
                        if dirty_base != Some(st.meta_dirty_gen)
                            || base > st.seq
                            || wal_seq < base
                            || wal_seq > st.seq
                        {
                            IncrementalPlan::Full
                        } else if wal_seq == st.seq {
                            IncrementalPlan::Skip
                        } else {
                            let mut deltas = Vec::new();
                            let mut expected = wal_seq;
                            let mut ops = 0usize;
                            let mut bytes = 0usize;
                            let mut full = false;
                            for d in st.log.iter().filter(|d| d.seq > base) {
                                // Thresholds track all deltas since state-latest
                                // base, not just this segment, so the WAL as a
                                // whole stays bounded until the next full persist.
                                ops = ops.saturating_add(d.adds.len() + d.removes.len());
                                for a in &d.adds {
                                    bytes = bytes.saturating_add(
                                        a.key.len()
                                            + a.parent.len()
                                            + a.xxh3.len()
                                            + a.class.len()
                                            + 32,
                                    );
                                }
                                for r in &d.removes {
                                    bytes = bytes.saturating_add(r.len() + 8);
                                }
                                if d.seq <= wal_seq {
                                    continue;
                                }
                                if expected == u64::MAX || d.seq != expected + 1 {
                                    full = true;
                                    break;
                                }
                                expected = d.seq;
                                deltas.push(d.clone());
                            }
                            if !full
                                && (expected != st.seq
                                    || (!oversize && (ops > WAL_MAX_OPS || bytes > WAL_MAX_BYTES)))
                            {
                                full = true;
                            }
                            if full {
                                IncrementalPlan::Full
                            } else {
                                IncrementalPlan::Wal {
                                    base_seq: wal_seq,
                                    first_seq: wal_seq.saturating_add(1),
                                    last_seq: st.seq,
                                    state_id: st.state_id,
                                    deltas,
                                }
                            }
                        }
                    }
                }
            }
        }
    };
    match plan {
        IncrementalPlan::Skip => Ok(()),
        IncrementalPlan::Full => {
            // Fall back to a full cycle for this namespace so state-latest and
            // snap-latest move together (the WAL cannot represent claims,
            // descriptor metadata or trimmed log history).
            let mut errors = Vec::new();
            if let Err(e) = persist_snapshot(state, ns, now_ms).await {
                errors.push(format!("snapshot {ns}: {e}"));
            }
            if let Err(e) = persist_state_inner(state, ns).await {
                errors.push(format!("state {ns}: {e}"));
            }
            if errors.is_empty() {
                Ok(())
            } else {
                Err(errors.join("; "))
            }
        }
        IncrementalPlan::Wal {
            base_seq,
            first_seq,
            last_seq,
            state_id,
            deltas,
        } => {
            let wal = PersistedWal {
                base_seq,
                base_state_id: state_id,
                deltas,
            };
            let compressed = match tokio::task::spawn_blocking(move || encode_zstd_json(&wal)).await
            {
                Ok(Ok(c)) => c,
                Ok(Err(e)) => {
                    state.metrics.persist_inc("v1_wal", "error");
                    return Err(e);
                }
                Err(e) => {
                    state.metrics.persist_inc("v1_wal", "error");
                    return Err(format!("wal encode task: {e}"));
                }
            };
            let key = wal_segment_key(&state.cfg.s3_bucket, ns, state_id, first_seq, last_seq);
            let opts = opts_for_bytes(compressed.len(), STATE_READ_MAX);
            let resp = match state
                .s3_timeout(store.put_opts(
                    &state.cfg.kvcat_meta_bucket,
                    &key,
                    &compressed,
                    &Default::default(),
                    &opts,
                ))
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    state.metrics.persist_inc("v1_wal", "error");
                    return Err(e.to_string());
                }
            };
            if resp.status != 200 {
                state.metrics.persist_inc("v1_wal", "error");
                return Err(format!("wal put status {}", resp.status));
            }
            state.metrics.persist_inc("v1_wal", "ok");
            state.metrics.wal_bytes_written_total.fetch_add(
                compressed.len() as u64,
                std::sync::atomic::Ordering::Relaxed,
            );
            state.mark_wal_persisted(ns, last_seq);
            let current_seq = state
                .namespaces
                .read()
                .unwrap()
                .get(ns)
                .map(|s| s.seq)
                .unwrap_or(last_seq);
            state.mark_persisted_clean(ns, last_seq, current_seq);
            Ok(())
        }
    }
}

/// Decode a compressed v1 state object using a streaming zstd decoder and a
/// 1 MiB BufReader feeding serde_json::from_reader (CP-02 design 2).
pub fn decode_state_body(body: &[u8]) -> Result<NsState, String> {
    let dec = zstd::stream::read::Decoder::new(std::io::Cursor::new(body))
        .map_err(|e| format!("zstd: {e}"))?;
    let reader = std::io::BufReader::with_capacity(1024 * 1024, dec);
    let mut ns_state: NsState =
        serde_json::from_reader(reader).map_err(|e| format!("json: {e}"))?;
    ns_state.ensure_filter();
    ns_state.rebuild_indexes();
    if !ns_state.log.is_empty() {
        let oldest = ns_state.log.front().map(|d| d.seq).unwrap_or(0);
        ns_state.log_floor = ns_state.log_floor.max(oldest.saturating_sub(1));
    }
    Ok(ns_state)
}

pub async fn decode_state_blocking(body: Vec<u8>) -> Result<NsState, String> {
    tokio::task::spawn_blocking(move || decode_state_body(&body))
        .await
        .map_err(|e| format!("decode task: {e}"))?
}

pub async fn load_state_at(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    key: &str,
) -> Option<NsState> {
    let opts = CallOpts {
        max_body: STATE_READ_MAX,
        timeout: Some(Duration::from_secs(60)),
    };
    let resp = tokio::time::timeout(
        Duration::from_secs(60),
        store.get_opts(meta_bucket, key, &opts),
    )
    .await
    .ok()?
    .ok()?;
    if resp.status != 200 {
        return None;
    }
    decode_state_blocking(resp.body).await.ok()
}

/// Fetch and decode a WAL object. Returns `(existed, parsed)` where
/// `existed` is true whenever the object might be present on disk (so a later
/// full persist clears it). All decode/GET failures are logged and ignored:
/// the WAL is an optimization, the base state remains authoritative.
async fn load_wal_at(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    key: &str,
    timeout_ms: u64,
    ns: &str,
) -> (bool, Option<PersistedWal>) {
    let ms = timeout_ms.max(1);
    match tokio::time::timeout(Duration::from_millis(ms), store.get(meta_bucket, key)).await {
        Ok(Ok(r)) if r.status == 404 => (false, None),
        Ok(Ok(r)) if r.status == 200 => (true, decode_wal_bytes(&r.body, ns)),
        Ok(Ok(r)) => {
            eprintln!(
                "kvs3-kvcat warning: WAL get for ns {ns} status {}; ignoring WAL",
                r.status
            );
            (true, None)
        }
        Ok(Err(e)) => {
            eprintln!("kvs3-kvcat warning: WAL get for ns {ns} failed: {e}; ignoring WAL");
            (true, None)
        }
        Err(_) => {
            eprintln!("kvs3-kvcat warning: WAL get for ns {ns} timed out; ignoring WAL");
            (true, None)
        }
    }
}

struct WalReplayOutcome {
    /// True when WAL objects (segments or legacy wal-latest.zst) may exist.
    wal_present: bool,
    /// True when at least one delta was applied beyond the base state seq.
    replayed: bool,
}

struct WalSegmentRef {
    key: String,
    state_id: u64,
    first_seq: u64,
    last_seq: u64,
}

/// Replay WAL segments (or the legacy single-object WAL) onto a loaded base
/// NsState.
///
/// - Segments are discovered by LISTing `kvcat-meta/{bucket}/{ns}/wal/`
///   (paginated) and sorted numerically by their `first_seq`/`last_seq` key
///   range. A LIST failure is logged and treated as "no WAL", leaving the
///   base state authoritative (same behavior as the old WAL fallback).
/// - If `wal/` has no objects, the legacy `wal-latest.zst` is fetched and
///   replayed with the old single-object validation. If any `wal/` object
///   exists the legacy key is ignored.
/// - Segments that are stale (`last_seq <= state.seq`), belong to another
///   state incarnation, or carry a mismatched `base_state_id` are ignored.
/// - Corrupt, missing, gapped or non-contiguous segments stop the replay loop
///   while keeping the already-applied contiguous prefix; the base state is
///   never discarded and startup does not fail.
/// - Overlapping segments (a failed-but-written segment followed by a wider
///   retry) have their already-applied prefix trimmed and are replayed from
///   the current state seq when contiguous.
async fn replay_wal_for_ns(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    bucket: &str,
    ns: &str,
    ns_state: &mut NsState,
    timeout_ms: u64,
    now_ms: u64,
) -> WalReplayOutcome {
    let base_seq = ns_state.seq;
    let prefix = wal_prefix(bucket, ns);
    let timeout = timeout_ms.max(1);
    let mut keys: Vec<String> = Vec::new();
    let mut token: Option<String> = None;
    loop {
        match timed_list(store, meta_bucket, &prefix, token.as_deref(), timeout).await {
            Ok(res) if res.status == 200 => {
                for e in res.keys {
                    if e.key.starts_with(&prefix) {
                        keys.push(e.key);
                    }
                }
                match res.next_token {
                    Some(t) => token = Some(t),
                    None => break,
                }
            }
            Ok(res) => {
                eprintln!(
                    "kvs3-kvcat warning: WAL list for ns {ns} status {}; using base state only",
                    res.status
                );
                return WalReplayOutcome {
                    wal_present: false,
                    replayed: false,
                };
            }
            Err(e) => {
                eprintln!(
                    "kvs3-kvcat warning: WAL list for ns {ns} failed: {e}; using base state only"
                );
                return WalReplayOutcome {
                    wal_present: false,
                    replayed: false,
                };
            }
        }
    }
    if keys.is_empty() {
        let (existed, wal) =
            load_wal_at(store, meta_bucket, &wal_key(bucket, ns), timeout, ns).await;
        let mut replayed = false;
        if let Some(wal) = wal {
            match apply_wal_to_ns(ns_state, &wal, now_ms) {
                Ok(final_seq) => {
                    replayed = final_seq != base_seq;
                    if replayed {
                        ns_state.ensure_filter();
                    }
                }
                Err(e) => eprintln!("kvs3-kvcat warning: ignoring WAL for ns {ns}: {e}"),
            }
        }
        if replayed {
            debug_verify_indexes(ns_state);
        }
        return WalReplayOutcome {
            wal_present: existed,
            replayed,
        };
    }
    let mut segs: Vec<WalSegmentRef> = Vec::new();
    for key in keys {
        match parse_wal_segment_key(bucket, ns, &key) {
            Some((state_id, first_seq, last_seq)) => segs.push(WalSegmentRef {
                key,
                state_id,
                first_seq,
                last_seq,
            }),
            None => eprintln!(
                "kvs3-kvcat warning: ignoring malformed WAL segment key for ns {ns}: {key}"
            ),
        }
    }
    segs.sort_by(|a, b| (a.first_seq, a.last_seq, &a.key).cmp(&(b.first_seq, b.last_seq, &b.key)));
    let mut replayed = false;
    for seg in segs {
        if seg.last_seq <= ns_state.seq {
            // Stale leftover from an older base or superseded by a full persist.
            continue;
        }
        if seg.state_id != ns_state.state_id {
            eprintln!(
                "kvs3-kvcat warning: ignoring WAL segment for ns {ns} with foreign state_id: {}",
                seg.key
            );
            continue;
        }
        let (_existed, maybe_wal) = load_wal_at(store, meta_bucket, &seg.key, timeout_ms, ns).await;
        let Some(wal) = maybe_wal else {
            eprintln!(
                "kvs3-kvcat warning: WAL segment for ns {ns} missing/corrupt: {}; stopping WAL replay",
                seg.key
            );
            break;
        };
        if wal.base_seq != seg.first_seq - 1
            || wal.deltas.first().map(|d| d.seq) != Some(seg.first_seq)
            || wal.deltas.last().map(|d| d.seq) != Some(seg.last_seq)
        {
            eprintln!(
                "kvs3-kvcat warning: WAL segment for ns {ns} does not match its key range: {}; stopping WAL replay",
                seg.key
            );
            break;
        }
        if wal.base_state_id != 0 && wal.base_state_id != ns_state.state_id {
            eprintln!(
                "kvs3-kvcat warning: ignoring WAL segment for ns {ns} base_state_id {} != state state_id {}: {}",
                wal.base_state_id, ns_state.state_id, seg.key
            );
            continue;
        }
        if wal.base_seq > ns_state.seq {
            eprintln!(
                "kvs3-kvcat warning: WAL segment for ns {ns} has a gap (base_seq {} > state seq {}): {}; stopping WAL replay",
                wal.base_seq, ns_state.seq, seg.key
            );
            break;
        }
        if wal.base_seq < ns_state.seq {
            // Overlap with already applied seqs: replay only the suffix.
            let trimmed: Vec<Delta> = wal
                .deltas
                .iter()
                .filter(|d| d.seq > ns_state.seq)
                .cloned()
                .collect();
            if trimmed.is_empty() {
                continue;
            }
            let trimmed_wal = PersistedWal {
                base_seq: ns_state.seq,
                base_state_id: wal.base_state_id,
                deltas: trimmed,
            };
            match apply_wal_to_ns(ns_state, &trimmed_wal, now_ms) {
                Ok(final_seq) => {
                    if final_seq != base_seq {
                        replayed = true;
                        ns_state.ensure_filter();
                    }
                }
                Err(e) => {
                    eprintln!(
                        "kvs3-kvcat warning: ignoring overlapping WAL segment for ns {ns}: {e}; stopping WAL replay"
                    );
                    break;
                }
            }
        } else {
            match apply_wal_to_ns(ns_state, &wal, now_ms) {
                Ok(final_seq) => {
                    if final_seq != base_seq {
                        replayed = true;
                        ns_state.ensure_filter();
                    }
                }
                Err(e) => {
                    eprintln!(
                        "kvs3-kvcat warning: ignoring WAL segment for ns {ns}: {e}; stopping WAL replay"
                    );
                    break;
                }
            }
        }
    }
    if replayed {
        debug_verify_indexes(ns_state);
    }
    WalReplayOutcome {
        wal_present: true,
        replayed,
    }
}

pub async fn load_state(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    bucket: &str,
    ns: &str,
) -> Option<NsState> {
    let primary = load_state_at(store, meta_bucket, &state_key(bucket, ns)).await;
    let mut ns_state = match primary {
        Some(s) => s,
        None => load_state_at(store, meta_bucket, &legacy_state_key(ns)).await?,
    };
    replay_wal_for_ns(
        store,
        meta_bucket,
        bucket,
        ns,
        &mut ns_state,
        10_000,
        real_now_ms(),
    )
    .await;
    Some(ns_state)
}

/// List namespaces persisted for `bucket`. Any LIST error is returned as Err so
/// startup can retry rather than silently treating the state as empty.
pub async fn list_persisted_namespaces_checked(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    bucket: &str,
    timeout_ms: u64,
) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    let new_prefix = format!("kvcat-meta/{bucket}/");
    let mut token: Option<String> = None;
    loop {
        let res = timed_list(
            store,
            meta_bucket,
            &new_prefix,
            token.as_deref(),
            timeout_ms,
        )
        .await
        .map_err(|e| format!("list {new_prefix}: {e}"))?;
        if res.status != 200 {
            return Err(format!("list {new_prefix} status {}", res.status));
        }
        for e in res.keys {
            if let Some(rest) = e.key.strip_prefix(&new_prefix) {
                if let Some(ns) = rest.strip_suffix("/state-latest.zst") {
                    if !ns.is_empty() && !ns.contains('/') && !out.contains(&ns.to_string()) {
                        out.push(ns.to_string());
                    }
                }
            }
        }
        match res.next_token {
            Some(t) => token = Some(t),
            None => break,
        }
    }
    if out.is_empty() {
        let mut token: Option<String> = None;
        loop {
            let res = timed_list(
                store,
                meta_bucket,
                "kvcat-meta/",
                token.as_deref(),
                timeout_ms,
            )
            .await
            .map_err(|e| format!("legacy list kvcat-meta/: {e}"))?;
            if res.status != 200 {
                return Err(format!("legacy list status {}", res.status));
            }
            for e in res.keys {
                if let Some(rest) = e.key.strip_prefix("kvcat-meta/") {
                    if let Some(ns) = rest.strip_suffix("/state-latest.zst") {
                        if !ns.is_empty() && !ns.contains('/') && !out.contains(&ns.to_string()) {
                            out.push(ns.to_string());
                        }
                    }
                }
            }
            match res.next_token {
                Some(t) => token = Some(t),
                None => break,
            }
        }
    }
    out.sort();
    Ok(out)
}

pub async fn list_persisted_namespaces(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    bucket: &str,
) -> Vec<String> {
    list_persisted_namespaces_checked(store, meta_bucket, bucket, 10_000)
        .await
        .unwrap_or_default()
}

/// Find top-level bucket partitions under kvcat-meta that do not belong to this
/// kvcat instance. They are isolated (never loaded/GC'd) and reported so the
/// operator can warn about a shared meta bucket serving another model bucket.
pub async fn foreign_partition_buckets(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    current_bucket: &str,
    timeout_ms: u64,
) -> Result<Vec<String>, String> {
    let mut found: BTreeSet<String> = BTreeSet::new();
    let mut token: Option<String> = None;
    loop {
        let res = timed_list(
            store,
            meta_bucket,
            "kvcat-meta/",
            token.as_deref(),
            timeout_ms,
        )
        .await
        .map_err(|e| format!("foreign partition list: {e}"))?;
        if res.status != 200 {
            return Err(format!("foreign partition list status {}", res.status));
        }
        for e in res.keys {
            let Some(rest) = e.key.strip_prefix("kvcat-meta/") else {
                continue;
            };
            let parts: Vec<&str> = rest.split('/').collect();
            if parts.len() == 3
                && (parts[2] == "state-latest.zst" || parts[2] == "snap-latest")
                && !parts[0].is_empty()
                && parts[0] != current_bucket
            {
                found.insert(parts[0].to_string());
            }
        }
        match res.next_token {
            Some(t) => token = Some(t),
            None => break,
        }
    }
    Ok(found.into_iter().collect())
}

/// Load persisted state into the live state for every namespace found for this bucket.
pub async fn load_all_persisted(state: &Arc<KvcatState>) -> usize {
    load_all_persisted_checked(state).await.unwrap_or_default()
}

pub async fn load_all_persisted_checked(state: &Arc<KvcatState>) -> Result<usize, String> {
    let Some(store) = state.store.clone() else {
        return Ok(0);
    };
    let namespaces = list_persisted_namespaces_checked(
        &store,
        &state.cfg.kvcat_meta_bucket,
        &state.cfg.s3_bucket,
        state.cfg.s3_timeout_ms,
    )
    .await?;
    let mut loaded = 0;
    let mut errors = Vec::new();
    for ns in namespaces {
        let primary_key = state_key(&state.cfg.s3_bucket, &ns);
        let primary_resp = match timed_get_state(
            state,
            &store,
            &state.cfg.kvcat_meta_bucket,
            &primary_key,
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("state get {ns}: {e}");
                state.mark_ns_failed(&ns, &msg);
                errors.push(msg);
                continue;
            }
        };
        let legacy_resp = if primary_resp.status == 404 {
            let key = legacy_state_key(&ns);
            match timed_get_state(state, &store, &state.cfg.kvcat_meta_bucket, &key).await {
                Ok(r) => Some(r),
                Err(e) => {
                    let msg = format!("legacy state get {ns}: {e}");
                    state.mark_ns_failed(&ns, &msg);
                    errors.push(msg);
                    continue;
                }
            }
        } else {
            None
        };
        let resp = match legacy_resp {
            Some(r) => r,
            None => primary_resp,
        };
        if resp.status == 404 {
            state.clear_ns_failed(&ns);
            continue;
        }
        if resp.status != 200 {
            let msg = format!("state get {ns} status {}", resp.status);
            state.mark_ns_failed(&ns, &msg);
            errors.push(msg);
            continue;
        }
        let mut ns_state: NsState = match decode_state_blocking(resp.body).await {
            Ok(s) => s,
            Err(e) => {
                let msg = format!("state decode {ns}: {e}");
                state.mark_ns_failed(&ns, &msg);
                errors.push(msg);
                continue;
            }
        };
        let now_ms = real_now_ms();
        ns_state.set_log_capacity(state.cfg.delta_log_capacity);
        ns_state.ensure_filter();
        ns_state.rebuild_indexes();
        if ns_state.last_active_ms == 0 {
            ns_state.last_active_ms = now_ms;
        }
        let base_seq = ns_state.seq;
        let outcome = replay_wal_for_ns(
            &store,
            &state.cfg.kvcat_meta_bucket,
            &state.cfg.s3_bucket,
            &ns,
            &mut ns_state,
            state.cfg.s3_timeout_ms,
            now_ms,
        )
        .await;
        let loaded_seq = ns_state.seq;
        {
            let mut map = state.namespaces.write().unwrap();
            map.insert(ns.clone(), ns_state);
            state
                .metrics
                .namespaces
                .store(map.len() as u64, std::sync::atomic::Ordering::Relaxed);
        }
        if outcome.replayed {
            // state-latest/snap-latest are at `base_seq`; the replayed WAL
            // covers up to `loaded_seq`. Full persist is still due until
            // state-latest catches up.
            state.mark_state_persisted_with_generation(&ns, base_seq, 0);
            state.mark_snapshot_persisted(&ns, base_seq);
            if outcome.wal_present {
                state.mark_wal_persisted(&ns, loaded_seq);
            }
        } else {
            // Both files were persisted at this seq: avoid rewriting them
            // until a delta advances the namespace.
            state.mark_loaded_persisted(&ns, loaded_seq);
            if outcome.wal_present {
                state.mark_wal_persisted(&ns, base_seq);
            }
        }
        state.clear_ns_failed(&ns);
        loaded += 1;
    }
    if errors.is_empty() {
        Ok(loaded)
    } else {
        Err(errors.join("; "))
    }
}

/// Errors surfaced by the boot state loader.
#[derive(Debug, Clone)]
pub enum BootLoadErr {
    /// Retryable transient error (GET timeout/5xx/connection/403): keep Loading.
    Transient(String),
    /// Decode/parse failure: mark namespace Failed (never overwrite).
    Failed(String),
}

/// Outcome of loading one namespace during boot (seq already rotated).
pub struct BootLoadOutcome {
    pub ns_state: NsState,
    pub truncated: Option<String>,
    pub wal_present: bool,
    pub wal_replayed: bool,
}

pub const WAL_RETRY_BUDGET: Duration = Duration::from_secs(300);

async fn sleep_backoff(ms: &mut u64) {
    tokio::time::sleep(Duration::from_millis(*ms)).await;
    *ms = (*ms * 2).min(30_000);
}

async fn boot_fetch_wal(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    key: &str,
    timeout_ms: u64,
    ns: &str,
    budget: Duration,
) -> Result<Option<PersistedWal>, String> {
    let started = std::time::Instant::now();
    let mut backoff = 500u64;
    let opts = CallOpts {
        max_body: STATE_READ_MAX,
        timeout: Some(Duration::from_secs(60)),
    };
    loop {
        let ms = timeout_ms.max(1);
        let res = tokio::time::timeout(
            Duration::from_millis(ms.max(60_000)),
            store.get_opts(meta_bucket, key, &opts),
        )
        .await;
        match res {
            Ok(Ok(r)) if r.status == 404 => return Ok(None),
            Ok(Ok(r)) if r.status == 200 => {
                let w = decode_wal_bytes(&r.body, ns);
                return match w {
                    Some(w) => Ok(Some(w)),
                    None => Err("wal_corrupt".to_string()),
                };
            }
            Ok(Ok(r)) if r.status >= 500 || r.status == 403 => {
                if started.elapsed() >= budget {
                    return Err(format!("wal_get_status_{}", r.status));
                }
            }
            Ok(Ok(r)) if r.status == 401 => {
                return Err("wal_get_status_401".to_string());
            }
            Ok(Ok(r)) => return Err(format!("wal_get_status_{}", r.status)),
            Ok(Err(_)) | Err(_) => {
                if started.elapsed() >= budget {
                    return Err("wal_get_timeout".to_string());
                }
            }
        }
        sleep_backoff(&mut backoff).await;
    }
}

async fn boot_list_wal(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    prefix: &str,
    timeout_ms: u64,
    budget: Duration,
) -> Result<Vec<String>, String> {
    let started = std::time::Instant::now();
    let mut backoff = 500u64;
    loop {
        let res = timed_list(store, meta_bucket, prefix, None, timeout_ms).await;
        match res {
            Ok(r) if r.status == 200 => {
                let mut keys: Vec<String> = r
                    .keys
                    .into_iter()
                    .map(|e| e.key)
                    .filter(|k| k.starts_with(prefix))
                    .collect();
                let mut token = r.next_token;
                let mut failed = false;
                while let Some(t) = token {
                    match timed_list(store, meta_bucket, prefix, Some(&t), timeout_ms).await {
                        Ok(r2) if r2.status == 200 => {
                            keys.extend(
                                r2.keys
                                    .into_iter()
                                    .map(|e| e.key)
                                    .filter(|k| k.starts_with(prefix)),
                            );
                            token = r2.next_token;
                        }
                        _ => {
                            failed = true;
                            break;
                        }
                    }
                }
                if !failed {
                    return Ok(keys);
                }
            }
            _ => {}
        }
        if started.elapsed() >= budget {
            return Err("wal_list".to_string());
        }
        sleep_backoff(&mut backoff).await;
    }
}

/// Boot WAL replay with retry/backoff up to `budget` and truncation on
/// corrupt/gap/missing segments. Applied prefix is always preserved.
#[allow(clippy::too_many_arguments)]
async fn replay_wal_boot(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    bucket: &str,
    ns: &str,
    ns_state: &mut NsState,
    timeout_ms: u64,
    now_ms: u64,
    budget: Duration,
) -> (bool, bool, Option<String>) {
    let base_seq = ns_state.seq;
    let prefix = wal_prefix(bucket, ns);
    let keys = match boot_list_wal(store, meta_bucket, &prefix, timeout_ms, budget).await {
        Ok(k) => k,
        Err(reason) => return (true, false, Some(reason)),
    };
    if keys.is_empty() {
        let wallet_key = wal_key(bucket, ns);
        match boot_fetch_wal(store, meta_bucket, &wallet_key, timeout_ms, ns, budget).await {
            Ok(None) => return (false, false, None),
            Err(reason) => return (true, false, Some(reason)),
            Ok(Some(wal)) => match apply_wal_to_ns(ns_state, &wal, now_ms) {
                Ok(final_seq) => {
                    let replayed = final_seq != base_seq;
                    if replayed {
                        ns_state.ensure_filter();
                    }
                    return (true, replayed, None);
                }
                Err(e) => {
                    eprintln!("kvs3-kvcat warning: boot ignoring WAL for ns {ns}: {e}");
                    return (true, false, Some("wal_corrupt".to_string()));
                }
            },
        }
    }
    let mut segs: Vec<WalSegmentRef> = Vec::new();
    for key in keys {
        match parse_wal_segment_key(bucket, ns, &key) {
            Some((state_id, first_seq, last_seq)) => segs.push(WalSegmentRef {
                key,
                state_id,
                first_seq,
                last_seq,
            }),
            None => eprintln!(
                "kvs3-kvcat warning: ignoring malformed WAL segment key for ns {ns}: {key}"
            ),
        }
    }
    segs.sort_by(|a, b| (a.first_seq, a.last_seq, &a.key).cmp(&(b.first_seq, b.last_seq, &b.key)));
    let mut replayed = false;
    let mut truncated: Option<String> = None;
    for seg in segs {
        if seg.last_seq <= ns_state.seq {
            continue;
        }
        if seg.state_id != ns_state.state_id {
            eprintln!(
                "kvs3-kvcat warning: ignoring WAL segment for ns {ns} with foreign state_id: {}",
                seg.key
            );
            continue;
        }
        let maybe_wal =
            match boot_fetch_wal(store, meta_bucket, &seg.key, timeout_ms, ns, budget).await {
                Ok(Some(w)) => w,
                Ok(None) => {
                    truncated = Some("wal_missing".to_string());
                    break;
                }
                Err(reason) => {
                    truncated = Some(reason);
                    break;
                }
            };
        if maybe_wal.base_seq != seg.first_seq - 1
            || maybe_wal.deltas.first().map(|d| d.seq) != Some(seg.first_seq)
            || maybe_wal.deltas.last().map(|d| d.seq) != Some(seg.last_seq)
        {
            truncated = Some("wal_corrupt".to_string());
            break;
        }
        if maybe_wal.base_state_id != 0 && maybe_wal.base_state_id != ns_state.state_id {
            eprintln!(
                "kvs3-kvcat warning: ignoring WAL segment for ns {ns} base_state_id mismatch: {}",
                seg.key
            );
            continue;
        }
        if maybe_wal.base_seq > ns_state.seq {
            truncated = Some("wal_gap".to_string());
            break;
        }
        let wal = if maybe_wal.base_seq < ns_state.seq {
            let trimmed: Vec<Delta> = maybe_wal
                .deltas
                .iter()
                .filter(|d| d.seq > ns_state.seq)
                .cloned()
                .collect();
            if trimmed.is_empty() {
                continue;
            }
            PersistedWal {
                base_seq: ns_state.seq,
                base_state_id: maybe_wal.base_state_id,
                deltas: trimmed,
            }
        } else {
            maybe_wal
        };
        match apply_wal_to_ns(ns_state, &wal, now_ms) {
            Ok(final_seq) => {
                if final_seq != base_seq {
                    replayed = true;
                    ns_state.ensure_filter();
                }
            }
            Err(e) => {
                eprintln!("kvs3-kvcat warning: boot WAL apply for ns {ns}: {e}");
                truncated = Some("wal_corrupt".to_string());
                break;
            }
        }
    }
    if replayed {
        debug_verify_indexes(ns_state);
    }
    (true, replayed, truncated)
}

/// One boot load attempt for a namespace: state GET (single attempt; caller
/// retries Transient with backoff), streaming decode, WAL replay with bounded
/// retries, then seq rotation and log reset.
pub async fn load_ns_boot_once(
    state: &Arc<KvcatState>,
    ns: &str,
    now_ms: u64,
    wal_budget: Duration,
) -> Result<BootLoadOutcome, BootLoadErr> {
    let store = state
        .store
        .clone()
        .ok_or_else(|| BootLoadErr::Failed("no object store".into()))?;
    let meta_bucket = &state.cfg.kvcat_meta_bucket;
    let opts = CallOpts {
        max_body: STATE_READ_MAX,
        timeout: Some(Duration::from_secs(60)),
    };
    let primary_key = state_key(&state.cfg.s3_bucket, ns);
    let primary = match state
        .s3_timeout(store.get_opts(meta_bucket, &primary_key, &opts))
        .await
    {
        Ok(r) => r,
        Err(e) => return Err(BootLoadErr::Transient(format!("state get {ns}: {e}"))),
    };
    let resp: Option<GetObject> = if primary.status == 404 {
        let legacy_key = legacy_state_key(ns);
        let legacy = match state
            .s3_timeout(store.get_opts(meta_bucket, &legacy_key, &opts))
            .await
        {
            Ok(r) => r,
            Err(e) => {
                return Err(BootLoadErr::Transient(format!(
                    "legacy state get {ns}: {e}"
                )))
            }
        };
        if legacy.status == 404 {
            None
        } else {
            Some(legacy)
        }
    } else {
        Some(primary)
    };
    let mut ns_state = match resp {
        None => NsState::default(),
        Some(resp) if resp.status == 200 => match decode_state_blocking(resp.body).await {
            Ok(s) => s,
            Err(e) => return Err(BootLoadErr::Failed(format!("state decode {ns}: {e}"))),
        },
        Some(resp) if resp.status == 401 || resp.status == 403 || resp.status >= 500 => {
            return Err(BootLoadErr::Transient(format!(
                "state get {ns} status {}",
                resp.status
            )));
        }
        Some(resp) => {
            return Err(BootLoadErr::Failed(format!(
                "state get {ns} status {}",
                resp.status
            )));
        }
    };
    ns_state.set_log_capacity(state.cfg.delta_log_capacity);
    ns_state.ensure_filter();
    ns_state.rebuild_indexes();
    if ns_state.last_active_ms == 0 {
        ns_state.last_active_ms = now_ms;
    }
    let (wal_present, wal_replayed, truncated) = replay_wal_boot(
        &store,
        meta_bucket,
        &state.cfg.s3_bucket,
        ns,
        &mut ns_state,
        state.cfg.s3_timeout_ms,
        now_ms,
        wal_budget,
    )
    .await;
    if let Some(reason) = &truncated {
        eprintln!(
            "ns_truncated{{ns={ns},reason={reason},last_seq={}}}",
            ns_state.seq
        );
        ns_state.truncated = Some(reason.clone());
        ns_state.state_id = crate::state::fresh_state_id();
    }
    // Seq rotation (CP-02 design 6): old engines get one 410 and reload.
    let new_seq = ns_state
        .seq
        .saturating_add(1_000_000_000)
        .max(now_ms.saturating_mul(1000));
    ns_state.seq = new_seq;
    ns_state.reset_log(new_seq);
    ns_state.snapshot = None;
    ns_state.filter = None;
    Ok(BootLoadOutcome {
        ns_state,
        truncated,
        wal_present,
        wal_replayed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvs3_common::ns::Descriptor;
    use kvs3_common::proto::ObjMeta;
    use kvs3_common::s3::memory::MemoryStore;
    use serde_json::json;

    use crate::config::Config;
    use crate::state::{Durability, ObjState};

    fn cfg() -> Config {
        let mut cfg = Config {
            s3_endpoint: "http://127.0.0.1:9100".into(),
            s3_bucket: "kv".into(),
            kvcat_meta_bucket: "meta".into(),
            ..Default::default()
        };
        cfg.parsed_features.segment_v1_unsafe = true;
        cfg
    }

    fn meta(key: &str) -> ObjMeta {
        ObjMeta {
            key: key.into(),
            len: 10,
            pos: 1,
            parent: "-".into(),
            class: "auto".into(),
            xxh3: "ab".into(),
            durability: String::new(),
            seg: String::new(),
            seg_off: 0,
            mac: String::new(),
        }
    }

    fn wal_segment_keys(store: &MemoryStore, bucket: &str, ns: &str) -> Vec<String> {
        let prefix = wal_prefix(bucket, ns);
        let (entries, _) = store.list_sync("meta", &prefix, None, 10_000);
        let mut keys: Vec<String> = entries.into_iter().map(|(k, _)| k).collect();
        keys.sort();
        keys
    }

    fn put_segment(
        store: &MemoryStore,
        bucket: &str,
        ns: &str,
        state_id: u64,
        base_seq: u64,
        base_state_id: u64,
        deltas: Vec<Delta>,
    ) {
        let first_seq = deltas.first().map(|d| d.seq).unwrap_or(base_seq + 1);
        let last_seq = deltas.last().map(|d| d.seq).unwrap_or(first_seq);
        let key = wal_segment_key(bucket, ns, state_id, first_seq, last_seq);
        let wal = PersistedWal {
            base_seq,
            base_state_id,
            deltas,
        };
        store.put_sync(
            "meta",
            &key,
            encode_zstd_json(&wal).unwrap(),
            Default::default(),
        );
    }

    fn delta(seq: u64, key: &str) -> Delta {
        Delta {
            seq,
            adds: vec![meta(key)],
            removes: vec![],
            tentative: vec![],
        }
    }

    #[tokio::test]
    async fn persist_and_load_roundtrip() {
        let store = Arc::new(MemoryStore::new());
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.claim("ns1", "i", 60, &["k1".into()], 0);
        state.publish("ns1", "i", &[meta("k1")], 100);
        let errors = persist_all(&state, 200).await;
        assert!(errors.is_empty(), "{errors:?}");
        // Verify snapshot body exists at expected key.
        let snap_obj = store
            .get_sync("meta", "kvcat-meta/kv/ns1/snap-latest")
            .unwrap();
        let snap = kvs3_common::snapfmt::decode_snapshot_bytes(&snap_obj.body).unwrap();
        assert_eq!(snap.keys, 1);
        assert_eq!(snap.seq, 1);
        // Load into fresh state.
        let state2 = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        let loaded = load_all_persisted(&state2).await;
        assert_eq!(loaded, 1);
        {
            let map = state2.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            assert!(ns.objs.contains_key("k1"));
            assert_eq!(ns.present_count(), 1);
            assert!(ns.present_keys.contains("k1"));
            // Snapshots are lazily built; the filter is restored on demand.
            assert!(ns.snapshot.is_none());
        }
        {
            let cache = state2.build_snapshot_cached("ns1", 250).await.unwrap();
            let f = kvs3_common::snapfmt::decode_snapshot_bytes(&cache.binary)
                .unwrap()
                .into_filter()
                .unwrap()
                .unwrap();
            assert!(f.contains(b"k1"));
        }
        // List persisted namespaces filters unrelated keys.
        store.put_sync(
            "meta",
            "kvcat-meta/other/state-latest.zst",
            b"notzstd".to_vec(),
            Default::default(),
        );
        store.put_sync(
            "meta",
            "kvcat-meta/irrelevant/file",
            b"x".to_vec(),
            Default::default(),
        );
        let store_dyn: Arc<dyn ObjectStore> = store.clone();
        let list = list_persisted_namespaces(&store_dyn, "meta", "kv").await;
        assert_eq!(list, vec!["ns1".to_string()]);
        // Corrupt zstd yields None.
        assert!(load_state(&store_dyn, "meta", "kv", "other")
            .await
            .is_none());
        assert!(load_state(&store_dyn, "meta", "kv", "missing")
            .await
            .is_none());
        // Missing store -> persist errors.
        let state3 = KvcatState::new(cfg(), None);
        assert!(persist_snapshot(&state3, "x", 0).await.is_err());
        assert!(persist_state(&state3, "x").await.is_err());
    }

    #[tokio::test]
    async fn persist_errors_on_bad_status() {
        struct StatusStore;
        #[async_trait::async_trait]
        impl ObjectStore for StatusStore {
            async fn get(
                &self,
                _: &str,
                _: &str,
            ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
                Ok(kvs3_common::s3::GetObject::default())
            }
            async fn put(
                &self,
                _: &str,
                _: &str,
                _: &[u8],
                _: &std::collections::BTreeMap<String, String>,
            ) -> Result<kvs3_common::s3::PutObjectResult, kvs3_common::s3::StoreError> {
                Ok(kvs3_common::s3::PutObjectResult {
                    status: 500,
                    etag: None,
                })
            }
            async fn head(
                &self,
                _: &str,
                _: &str,
            ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
                Err(kvs3_common::s3::StoreError::Http("x".into()))
            }
            async fn delete_objects(
                &self,
                _: &str,
                _: &[String],
            ) -> Result<kvs3_common::s3::DeleteResult, kvs3_common::s3::StoreError> {
                Err(kvs3_common::s3::StoreError::Http("x".into()))
            }
            async fn list(
                &self,
                _: &str,
                _: Option<&str>,
                _: Option<u32>,
                _: Option<&str>,
            ) -> Result<kvs3_common::s3::ListResult, kvs3_common::s3::StoreError> {
                Err(kvs3_common::s3::StoreError::Http("x".into()))
            }
        }
        let state = Arc::new(KvcatState::new(cfg(), Some(Arc::new(StatusStore))));
        state.ensure_ns("n");
        let errs = persist_all(&state, 10).await;
        assert_eq!(errs.len(), 2);
        let state_empty = Arc::new(KvcatState::new(cfg(), Some(Arc::new(StatusStore))));
        assert_eq!(load_all_persisted(&state_empty).await, 0);
        let state_none = KvcatState::new(cfg(), None);
        assert_eq!(load_all_persisted(&Arc::new(state_none)).await, 0);
    }
    #[tokio::test]
    async fn load_failure_marks_ns_and_blocks_persist_overwrite() {
        let store = Arc::new(MemoryStore::new());
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.ensure_ns("good");
        state.claim("good", "i", 60, &["k1".into()], 0);
        state.publish("good", "i", &[meta("k1")], 100);
        persist_state(&state, "good").await.unwrap();
        // Add a corrupt state object for another namespace.
        store.put_sync(
            "meta",
            &state_key("kv", "bad"),
            b"not-zstd".to_vec(),
            Default::default(),
        );
        let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        let err = load_all_persisted_checked(&loader).await.unwrap_err();
        assert!(err.contains("bad"), "{err}");
        assert!(loader.ns_persist_failed("bad"));
        assert!(!loader.ns_persist_failed("good"));
        assert!(loader.namespaces.read().unwrap().contains_key("good"));
        assert!(!loader.namespaces.read().unwrap().contains_key("bad"));
        assert_eq!(
            loader
                .metrics
                .persisted_load_errors_total
                .load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        // persist_all must skip the failed namespace and leave its bytes intact.
        let before = store.get_sync("meta", &state_key("kv", "bad")).unwrap();
        let errs = persist_all(&loader, 500).await;
        assert!(errs
            .iter()
            .any(|e| e.contains("skipping failed-load ns bad")));
        let after = store.get_sync("meta", &state_key("kv", "bad")).unwrap();
        assert_eq!(before.body, after.body);
    }

    #[tokio::test]
    async fn foreign_partition_isolated() {
        let store = Arc::new(MemoryStore::new());
        // Persist a namespace for bucket "kv".
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.ensure_ns("ns1");
        state.claim("ns1", "i", 60, &["k1".into()], 0);
        state.publish("ns1", "i", &[meta("k1")], 100);
        persist_state(&state, "ns1").await.unwrap();
        // Another bucket's partition in the same meta bucket.
        store.put_sync(
            "meta",
            &state_key("other", "ns2"),
            b"foreign-state".to_vec(),
            Default::default(),
        );
        let store_dyn: Arc<dyn ObjectStore> = store.clone();
        let foreign = foreign_partition_buckets(&store_dyn, "meta", "kv", 1000)
            .await
            .unwrap();
        assert_eq!(foreign, vec!["other".to_string()]);
        let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
        assert!(loader.namespaces.read().unwrap().contains_key("ns1"));
        assert!(!loader.namespaces.read().unwrap().contains_key("ns2"));
        // Foreign bytes are untouched.
        assert_eq!(
            store
                .get_sync("meta", &state_key("other", "ns2"))
                .unwrap()
                .body,
            b"foreign-state"
        );
    }

    #[tokio::test]
    async fn list_errors_propagate() {
        struct ListErrStore;
        #[async_trait::async_trait]
        impl ObjectStore for ListErrStore {
            async fn get(
                &self,
                _: &str,
                _: &str,
            ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
                Err(kvs3_common::s3::StoreError::Http("x".into()))
            }
            async fn put(
                &self,
                _: &str,
                _: &str,
                _: &[u8],
                _: &std::collections::BTreeMap<String, String>,
            ) -> Result<kvs3_common::s3::PutObjectResult, kvs3_common::s3::StoreError> {
                Err(kvs3_common::s3::StoreError::Http("x".into()))
            }
            async fn head(
                &self,
                _: &str,
                _: &str,
            ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
                Err(kvs3_common::s3::StoreError::Http("x".into()))
            }
            async fn delete_objects(
                &self,
                _: &str,
                _: &[String],
            ) -> Result<kvs3_common::s3::DeleteResult, kvs3_common::s3::StoreError> {
                Err(kvs3_common::s3::StoreError::Http("x".into()))
            }
            async fn list(
                &self,
                _: &str,
                _: Option<&str>,
                _: Option<u32>,
                _: Option<&str>,
            ) -> Result<kvs3_common::s3::ListResult, kvs3_common::s3::StoreError> {
                Ok(kvs3_common::s3::ListResult {
                    status: 503,
                    keys: vec![],
                    next_token: None,
                })
            }
        }
        let state = Arc::new(KvcatState::new(cfg(), Some(Arc::new(ListErrStore))));
        let err = load_all_persisted_checked(&state).await.unwrap_err();
        assert!(err.contains("status 503"), "{err}");
        assert!(state.namespaces.read().unwrap().is_empty());
    }

    #[tokio::test]
    async fn legacy_state_key_fallback() {
        let store = Arc::new(MemoryStore::new());
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.ensure_ns("old");
        state.claim("old", "i", 60, &["k1".into()], 0);
        state.publish("old", "i", &[meta("k1")], 100);
        // Write state under legacy key only.
        let ns_state = {
            let map = state.namespaces.read().unwrap();
            map.get("old").unwrap().clone()
        };
        let raw = serde_json::to_vec(&ns_state).unwrap();
        let compressed = zstd::stream::encode_all(raw.as_slice(), 3).unwrap();
        store.put_sync(
            "meta",
            &legacy_state_key("old"),
            compressed,
            Default::default(),
        );
        let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
        let map = loader.namespaces.read().unwrap();
        assert!(map.contains_key("old"));
        assert_eq!(map.get("old").unwrap().present_count(), 1);
    }
    #[tokio::test]
    async fn persist_skips_unchanged_and_writes_dirty() {
        let store = Arc::new(MemoryStore::new());
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.ensure_ns("ns1");
        state.claim("ns1", "i", 60, &["k1".into()], 0);
        state.publish("ns1", "i", &[meta("k1")], 100);
        let errs = persist_all(&state, 10).await;
        assert!(errs.is_empty(), "{errs:?}");
        let w1 = store.write_count();
        assert_eq!(w1, 2, "new ns writes snapshot + state");
        // No seq change: both files are skipped.
        let errs = persist_all(&state, 20).await;
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(store.write_count(), w1);
        // Explicit persist calls also skip.
        persist_snapshot(&state, "ns1", 30).await.unwrap();
        persist_state(&state, "ns1").await.unwrap();
        assert_eq!(store.write_count(), w1);
        // A seq change is dirty and rewrites both files.
        state.claim("ns1", "i", 60, &["k2".into()], 0);
        state.publish("ns1", "i", &[meta("k2")], 40);
        let errs = persist_all(&state, 50).await;
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(store.write_count(), w1 + 2);
        // Loading marks the loaded seq as persisted: shutdown persist skips clean.
        let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted(&loader).await, 1);
        let w2 = store.write_count();
        let errs = persist_all(&loader, 60).await;
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(store.write_count(), w2);
        // Dirtying after load writes again.
        loader.claim("ns1", "i", 60, &["k3".into()], 0);
        loader.publish("ns1", "i", &[meta("k3")], 70);
        let errs = persist_all(&loader, 80).await;
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(store.write_count(), w2 + 2);
    }

    #[tokio::test]
    async fn descriptor_only_dirty_writes_and_idle_or_loaded_skips() {
        let store = Arc::new(MemoryStore::new());
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.ensure_ns("ns1");
        let errs = persist_all(&state, 10).await;
        assert!(errs.is_empty(), "{errs:?}");
        let w1 = store.write_count();
        assert_eq!(w1, 2, "baseline writes snapshot + state");
        // Idle: no seq or descriptor change -> skip.
        assert!(persist_all(&state, 20).await.is_empty());
        assert_eq!(store.write_count(), w1);
        // First descriptor registration changes no seq but is dirty for state.
        let d1 = Descriptor::new("ns1", "i", "t", json!({"model_fp": "aa"})).unwrap();
        assert_eq!(state.register("ns1", "i", &d1).status, "ok");
        assert!(persist_all(&state, 30).await.is_empty());
        assert_eq!(
            store.write_count(),
            w1 + 1,
            "state only, snapshot seq unchanged"
        );
        assert!(persist_all(&state, 40).await.is_empty());
        assert_eq!(store.write_count(), w1 + 1);
        // fill_none_hash also dirties descriptor-only metadata.
        let d2 = Descriptor::new(
            "ns1",
            "i",
            "t",
            json!({"model_fp": "aa", "none_hash_fp": "fp1"}),
        )
        .unwrap();
        assert_eq!(state.register("ns1", "i", &d2).status, "ok");
        assert!(persist_all(&state, 50).await.is_empty());
        assert_eq!(store.write_count(), w1 + 2);
        assert!(persist_all(&state, 60).await.is_empty());
        assert_eq!(store.write_count(), w1 + 2);
        // Loaded baseline is clean and the persisted descriptor is intact.
        let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted(&loader).await, 1);
        {
            let map = loader.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            let d = ns.descriptor.as_ref().unwrap();
            assert_eq!(d.fields["none_hash_fp"], json!("fp1"));
        }
        let w2 = store.write_count();
        assert!(persist_all(&loader, 70).await.is_empty());
        assert_eq!(store.write_count(), w2, "loaded ns skips persist");
        // Re-registering the same completed descriptor does not dirty.
        assert_eq!(loader.register("ns1", "i", &d2).status, "ok");
        assert!(persist_all(&loader, 80).await.is_empty());
        assert_eq!(store.write_count(), w2);
    }

    #[tokio::test]
    async fn descriptor_dirty_failure_does_not_mark_clean() {
        let store = Arc::new(FailOnceStore {
            inner: MemoryStore::new(),
            fail_next: std::sync::atomic::AtomicBool::new(false),
        });
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.ensure_ns("ns1");
        let errs = persist_all(&state, 10).await;
        assert!(errs.is_empty(), "{errs:?}");
        let w = store.inner.write_count();
        let d1 = Descriptor::new("ns1", "i", "t", json!({"model_fp": "aa"})).unwrap();
        assert_eq!(state.register("ns1", "i", &d1).status, "ok");
        store
            .fail_next
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let errs = persist_all(&state, 20).await;
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert_eq!(store.inner.write_count(), w);
        assert_eq!(state.persisted_state_seq("ns1"), Some(0));
        assert_eq!(state.persisted_state_dirty_gen("ns1"), Some(0));
        // Failure did not mark the descriptor generation clean: retry writes.
        let errs = persist_all(&state, 30).await;
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(store.inner.write_count(), w + 1);
        assert_eq!(state.persisted_state_dirty_gen("ns1"), Some(1));
    }

    struct GatedPutStore {
        inner: MemoryStore,
        gate_next_put: std::sync::atomic::AtomicBool,
        started: Arc<tokio::sync::Semaphore>,
        release: Arc<tokio::sync::Semaphore>,
    }

    #[async_trait::async_trait]
    impl ObjectStore for GatedPutStore {
        async fn get(
            &self,
            bucket: &str,
            key: &str,
        ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
            self.inner.get(bucket, key).await
        }
        async fn put(
            &self,
            bucket: &str,
            key: &str,
            body: &[u8],
            meta: &std::collections::BTreeMap<String, String>,
        ) -> Result<kvs3_common::s3::PutObjectResult, kvs3_common::s3::StoreError> {
            if self
                .gate_next_put
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                self.started.add_permits(1);
                let _ = self.release.acquire().await;
            }
            self.inner.put(bucket, key, body, meta).await
        }
        async fn head(
            &self,
            bucket: &str,
            key: &str,
        ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
            self.inner.head(bucket, key).await
        }
        async fn delete_objects(
            &self,
            bucket: &str,
            keys: &[String],
        ) -> Result<kvs3_common::s3::DeleteResult, kvs3_common::s3::StoreError> {
            self.inner.delete_objects(bucket, keys).await
        }
        async fn list(
            &self,
            bucket: &str,
            prefix: Option<&str>,
            max_keys: Option<u32>,
            token: Option<&str>,
        ) -> Result<kvs3_common::s3::ListResult, kvs3_common::s3::StoreError> {
            self.inner.list(bucket, prefix, max_keys, token).await
        }
    }

    #[tokio::test]
    async fn descriptor_dirty_during_put_is_not_cleared() {
        let store = Arc::new(GatedPutStore {
            inner: MemoryStore::new(),
            gate_next_put: std::sync::atomic::AtomicBool::new(false),
            started: Arc::new(tokio::sync::Semaphore::new(0)),
            release: Arc::new(tokio::sync::Semaphore::new(0)),
        });
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.ensure_ns("ns1");
        persist_state(&state, "ns1").await.unwrap();
        assert_eq!(store.inner.write_count(), 1);
        let d1 = Descriptor::new("ns1", "i", "t", json!({"model_fp": "aa"})).unwrap();
        assert_eq!(state.register("ns1", "i", &d1).status, "ok");
        store
            .gate_next_put
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let st2 = state.clone();
        let task = tokio::spawn(async move { persist_state(&st2, "ns1").await });
        store.started.acquire().await.unwrap().forget();
        // A descriptor-only dirty mutation arrives while the first PUT is
        // still in flight; it must not be cleared when that PUT completes.
        let d2 = Descriptor::new(
            "ns1",
            "i",
            "t",
            json!({"model_fp": "aa", "none_hash_fp": "fp2"}),
        )
        .unwrap();
        assert_eq!(state.register("ns1", "i", &d2).status, "ok");
        store.release.add_permits(1);
        task.await.unwrap().unwrap();
        assert_eq!(store.inner.write_count(), 2);
        // Since gen advanced during the PUT, a follow-up persist writes again.
        persist_state(&state, "ns1").await.unwrap();
        assert_eq!(store.inner.write_count(), 3);
        persist_state(&state, "ns1").await.unwrap();
        assert_eq!(store.inner.write_count(), 3);
        let store_dyn: Arc<dyn ObjectStore> = store.clone();
        let loaded = load_state(&store_dyn, "meta", "kv", "ns1").await.unwrap();
        assert_eq!(
            loaded.descriptor.unwrap().fields["none_hash_fp"],
            json!("fp2")
        );
    }

    struct FailOnceStore {
        inner: MemoryStore,
        fail_next: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl ObjectStore for FailOnceStore {
        async fn get(
            &self,
            bucket: &str,
            key: &str,
        ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
            self.inner.get(bucket, key).await
        }
        async fn put(
            &self,
            bucket: &str,
            key: &str,
            body: &[u8],
            meta: &std::collections::BTreeMap<String, String>,
        ) -> Result<kvs3_common::s3::PutObjectResult, kvs3_common::s3::StoreError> {
            if self
                .fail_next
                .swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                return Ok(kvs3_common::s3::PutObjectResult {
                    status: 500,
                    etag: None,
                });
            }
            self.inner.put(bucket, key, body, meta).await
        }
        async fn head(
            &self,
            bucket: &str,
            key: &str,
        ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
            self.inner.head(bucket, key).await
        }
        async fn delete_objects(
            &self,
            bucket: &str,
            keys: &[String],
        ) -> Result<kvs3_common::s3::DeleteResult, kvs3_common::s3::StoreError> {
            self.inner.delete_objects(bucket, keys).await
        }
        async fn list(
            &self,
            bucket: &str,
            prefix: Option<&str>,
            max_keys: Option<u32>,
            token: Option<&str>,
        ) -> Result<kvs3_common::s3::ListResult, kvs3_common::s3::StoreError> {
            self.inner.list(bucket, prefix, max_keys, token).await
        }
    }

    #[tokio::test]
    async fn persist_failure_does_not_mark_clean() {
        let store = Arc::new(FailOnceStore {
            inner: MemoryStore::new(),
            fail_next: std::sync::atomic::AtomicBool::new(false),
        });
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.ensure_ns("ns1");
        state.claim("ns1", "i", 60, &["k1".into()], 0);
        state.publish("ns1", "i", &[meta("k1")], 100);
        // State put fails: seq not marked, retry writes.
        store
            .fail_next
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(persist_state(&state, "ns1").await.is_err());
        assert_eq!(state.persisted_state_seq("ns1"), None);
        assert_eq!(store.inner.write_count(), 0);
        persist_state(&state, "ns1").await.unwrap();
        assert_eq!(state.persisted_state_seq("ns1"), Some(1));
        assert_eq!(store.inner.write_count(), 1);
        // Snapshot put fails: snapshot seq not marked, retry writes.
        store
            .fail_next
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(persist_snapshot(&state, "ns1", 110).await.is_err());
        assert_eq!(state.persisted_snapshot_seq("ns1"), None);
        persist_snapshot(&state, "ns1", 120).await.unwrap();
        assert_eq!(state.persisted_snapshot_seq("ns1"), Some(1));
        assert_eq!(store.inner.write_count(), 2);
        assert_eq!(store.inner.write_count(), 2);
    }

    #[tokio::test]
    async fn load_accepts_persisted_snapshot_field() {
        let store = Arc::new(MemoryStore::new());
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.ensure_ns("old");
        state.claim("old", "i", 60, &["k1".into()], 0);
        state.publish("old", "i", &[meta("k1")], 100);
        let f = kvs3_common::fuse16::Fuse16::build(&[b"k1".to_vec()]).unwrap();
        let mut ns_state = {
            let map = state.namespaces.read().unwrap();
            map.get("old").unwrap().clone()
        };
        ns_state.snapshot = Some(kvs3_common::proto::Snapshot {
            ns: "old".into(),
            seq: ns_state.seq,
            keys: 1,
            filter: Some(f.to_snapshot()),
            built_at_ms: 100,
        });
        let raw = serde_json::to_vec(&ns_state).unwrap();
        let compressed = zstd::stream::encode_all(raw.as_slice(), 3).unwrap();
        store.put_sync(
            "meta",
            &state_key("kv", "old"),
            compressed,
            Default::default(),
        );
        let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted(&loader).await, 1);
        let map = loader.namespaces.read().unwrap();
        let loaded = map.get("old").unwrap();
        assert!(loaded.filter.is_some());
        assert!(loaded.filter.as_ref().unwrap().contains(b"k1"));
    }

    #[tokio::test]
    async fn incremental_wal_roundtrip_and_full_compaction() {
        let store = Arc::new(MemoryStore::new());
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.ensure_ns("ns1");
        state.claim("ns1", "i", 60, &["k1".into()], 0);
        state.publish("ns1", "i", &[meta("k1")], 100);
        let errs = persist_all(&state, 200).await;
        assert!(errs.is_empty(), "{errs:?}");
        let base_writes = store.write_count();

        // seq 2: publish k2, seq 3: tombstone k1.
        state.publish("ns1", "i", &[meta("k2")], 300);
        {
            let mut map = state.namespaces.write().unwrap();
            assert!(map.get_mut("ns1").unwrap().tombstone("k1", 400));
        }
        let errs = persist_incremental_all(&state, 500).await;
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(
            store.write_count(),
            base_writes + 1,
            "incremental writes only the WAL object"
        );
        assert_eq!(state.persisted_state_seq("ns1"), Some(1));
        assert_eq!(state.persisted_wal_seq("ns1"), Some(3));
        assert!(state.wal_is_present("ns1"));
        let state_id = {
            let map = state.namespaces.read().unwrap();
            map.get("ns1").unwrap().state_id
        };
        let seg_key = wal_segment_key("kv", "ns1", state_id, 2, 3);
        let wal_obj = store.get_sync("meta", &seg_key).unwrap();
        let wal = decode_wal_bytes(&wal_obj.body, "ns1").unwrap();
        assert_eq!(wal.base_seq, 1);
        assert_eq!(wal.deltas.len(), 2);
        assert_eq!(wal.deltas[0].seq, 2);
        assert_eq!(wal.deltas[1].seq, 3);
        assert!(store.get_sync("meta", &wal_key("kv", "ns1")).is_none());
        assert_eq!(wal_segment_keys(&store, "kv", "ns1"), vec![seg_key.clone()]);
        // No new changes since the WAL write: skip.
        let errs = persist_incremental_all(&state, 550).await;
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(store.write_count(), base_writes + 1);

        // Restart: base state-latest (seq 1) + WAL (deltas 2, 3).
        let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
        {
            let map = loader.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            assert_eq!(ns.seq, 3);
            assert!(matches!(
                ns.objs.get("k2").unwrap().state,
                ObjState::Present
            ));
            assert!(matches!(
                ns.objs.get("k1").unwrap().state,
                ObjState::Tomb { .. }
            ));
            assert_eq!(ns.present_count(), 1);
            assert!(ns.present_keys.contains("k2"));
            assert!(!ns.present_keys.contains("k1"));
            assert!(ns.leaf_index.iter().any(|(_, _, k)| k == "k2"));
            assert!(!ns.leaf_index.iter().any(|(_, _, k)| k == "k1"));
            assert_eq!(ns.log.len(), 3, "base log + replayed deltas");
            assert!(ns.snapshot.is_none());
        }
        assert_eq!(loader.persisted_state_seq("ns1"), Some(1));
        assert_eq!(loader.persisted_wal_seq("ns1"), Some(3));
        // load_state replays the same WAL.
        let store_dyn: Arc<dyn ObjectStore> = store.clone();
        let via_helper = load_state(&store_dyn, "meta", "kv", "ns1").await.unwrap();
        assert_eq!(via_helper.seq, 3);
        assert_eq!(via_helper.present_count(), 1);
        assert!(via_helper.objs.contains_key("k2"));

        // Full persist cleans up the WAL segments (no empty WAL write).
        let w2 = store.write_count();
        let errs = persist_all(&loader, 600).await;
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(store.write_count(), w2 + 2, "snapshot + state only");
        assert!(store.get_sync("meta", &seg_key).is_none());
        assert!(store.get_sync("meta", &wal_key("kv", "ns1")).is_none());
        assert!(wal_segment_keys(&store, "kv", "ns1").is_empty());
        assert_eq!(loader.persisted_state_seq("ns1"), Some(3));
        assert_eq!(loader.persisted_wal_seq("ns1"), None);
        assert!(!loader.wal_is_present("ns1"));
        let errs = persist_all(&loader, 650).await;
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(store.write_count(), w2 + 2, "clean after full persist");

        // Reload: state is already at seq 3 and no WAL exists.
        let loader2 = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader2).await.unwrap(), 1);
        {
            let map = loader2.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            assert_eq!(ns.seq, 3);
            assert_eq!(ns.present_count(), 1);
            assert!(matches!(
                ns.objs.get("k2").unwrap().state,
                ObjState::Present
            ));
        }
        assert_eq!(loader2.persisted_state_seq("ns1"), Some(3));
        assert_eq!(loader2.persisted_wal_seq("ns1"), None);
        assert!(!loader2.wal_is_present("ns1"));
    }

    #[tokio::test]
    async fn incremental_without_base_state_falls_back_to_full() {
        let store = Arc::new(MemoryStore::new());
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.ensure_ns("ns1");
        state.claim("ns1", "i", 60, &["k1".into()], 0);
        state.publish("ns1", "i", &[meta("k1")], 100);
        assert_eq!(state.persisted_state_seq("ns1"), None);
        let w = store.write_count();
        let errs = persist_incremental_all(&state, 200).await;
        assert!(errs.is_empty(), "{errs:?}");
        // No WAL existed: full fallback writes snapshot + state only.
        assert_eq!(store.write_count(), w + 2);
        assert!(store.get_sync("meta", &state_key("kv", "ns1")).is_some());
        assert!(store.get_sync("meta", &wal_key("kv", "ns1")).is_none());
        assert!(wal_segment_keys(&store, "kv", "ns1").is_empty());
        assert_eq!(state.persisted_state_seq("ns1"), Some(1));
        assert!(!state.wal_is_present("ns1"));
    }

    #[tokio::test]
    async fn invalid_wal_is_ignored() {
        let store = Arc::new(MemoryStore::new());
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.ensure_ns("ns1");
        state.claim("ns1", "i", 60, &["k1".into()], 0);
        state.publish("ns1", "i", &[meta("k1")], 100);
        let errs = persist_all(&state, 200).await;
        assert!(errs.is_empty(), "{errs:?}");
        let base_state_id = {
            let map = state.namespaces.read().unwrap();
            map.get("ns1").unwrap().state_id
        };
        let wal_key_ns = wal_key("kv", "ns1");

        // 1) base_seq mismatch.
        let mismatch = PersistedWal {
            base_seq: 99,
            base_state_id,
            deltas: vec![Delta {
                seq: 100,
                adds: vec![meta("ghost")],
                removes: vec![],
                tentative: vec![],
            }],
        };
        store.put_sync(
            "meta",
            &wal_key_ns,
            encode_zstd_json(&mismatch).unwrap(),
            Default::default(),
        );
        let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
        {
            let map = loader.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            assert_eq!(ns.seq, 1);
            assert!(!ns.objs.contains_key("ghost"));
            assert_eq!(ns.present_count(), 1);
        }
        assert_eq!(loader.persisted_state_seq("ns1"), Some(1));

        // 2) Corrupt zstd body.
        store.put_sync(
            "meta",
            &wal_key_ns,
            b"not-zstd".to_vec(),
            Default::default(),
        );
        let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
        {
            let map = loader.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            assert_eq!(ns.seq, 1);
            assert!(!ns.objs.contains_key("ghost"));
        }

        // 3) Non-contiguous delta seqs (skip seq 2).
        let gap = PersistedWal {
            base_seq: 1,
            base_state_id,
            deltas: vec![Delta {
                seq: 3,
                adds: vec![meta("ghost")],
                removes: vec![],
                tentative: vec![],
            }],
        };
        store.put_sync(
            "meta",
            &wal_key_ns,
            encode_zstd_json(&gap).unwrap(),
            Default::default(),
        );
        let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
        {
            let map = loader.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            assert_eq!(ns.seq, 1);
            assert!(!ns.objs.contains_key("ghost"));
        }

        // 4) Wrong namespace incarnation (stale WAL after reclaim/recreate).
        let stale = PersistedWal {
            base_seq: 1,
            base_state_id: base_state_id ^ 0xFF,
            deltas: vec![Delta {
                seq: 2,
                adds: vec![meta("ghost")],
                removes: vec![],
                tentative: vec![],
            }],
        };
        store.put_sync(
            "meta",
            &wal_key_ns,
            encode_zstd_json(&stale).unwrap(),
            Default::default(),
        );
        let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
        {
            let map = loader.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            assert_eq!(ns.seq, 1);
            assert!(!ns.objs.contains_key("ghost"));
            assert_eq!(ns.present_count(), 1);
        }
    }

    #[tokio::test]
    async fn log_overflow_triggers_full_persist() {
        let mut c = cfg();
        c.delta_log_capacity = 2;
        let store = Arc::new(MemoryStore::new());
        let state = Arc::new(KvcatState::new(c.clone(), Some(store.clone())));
        state.ensure_ns("ns1");
        state.claim("ns1", "i", 60, &["k1".into()], 0);
        state.publish("ns1", "i", &[meta("k1")], 100);
        assert!(persist_all(&state, 200).await.is_empty());
        // Publish 3 more keys: seq 4, log capacity 2 drops delta seq 2 (the
        // first delta after the persisted base seq 1).
        state.publish("ns1", "i", &[meta("k2")], 210);
        state.publish("ns1", "i", &[meta("k3")], 220);
        state.publish("ns1", "i", &[meta("k4")], 230);
        let w = store.write_count();
        let errs = persist_incremental_all(&state, 300).await;
        assert!(errs.is_empty(), "{errs:?}");
        // Full fallback writes snapshot + state (no WAL existed).
        assert_eq!(store.write_count(), w + 2);
        assert!(store.get_sync("meta", &wal_key("kv", "ns1")).is_none());
        assert_eq!(state.persisted_state_seq("ns1"), Some(4));
        let store_dyn: Arc<dyn ObjectStore> = store.clone();
        let loaded = load_state(&store_dyn, "meta", "kv", "ns1").await.unwrap();
        assert_eq!(loaded.seq, 4);
        assert_eq!(loaded.present_count(), 4);
    }

    #[tokio::test]
    async fn wal_keys_excluded_from_namespace_and_foreign_lists() {
        let store = Arc::new(MemoryStore::new());
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.ensure_ns("ns1");
        state.claim("ns1", "i", 60, &["k1".into()], 0);
        state.publish("ns1", "i", &[meta("k1")], 100);
        assert!(persist_all(&state, 200).await.is_empty());
        // WAL-looking keys without state-latest must not be namespaces or
        // foreign partitions.
        store.put_sync(
            "meta",
            &wal_key("kv", "ns2"),
            b"x".to_vec(),
            Default::default(),
        );
        store.put_sync(
            "meta",
            &wal_key("other", "ns9"),
            b"x".to_vec(),
            Default::default(),
        );
        store.put_sync(
            "meta",
            &wal_segment_key("kv", "ns3", 7, 2, 3),
            b"x".to_vec(),
            Default::default(),
        );
        store.put_sync(
            "meta",
            &wal_segment_key("other", "ns8", 7, 2, 3),
            b"x".to_vec(),
            Default::default(),
        );
        let store_dyn: Arc<dyn ObjectStore> = store.clone();
        let list = list_persisted_namespaces(&store_dyn, "meta", "kv").await;
        assert_eq!(list, vec!["ns1".to_string()]);
        let foreign = foreign_partition_buckets(&store_dyn, "meta", "kv", 1000)
            .await
            .unwrap();
        assert!(foreign.is_empty(), "{foreign:?}");
    }

    #[tokio::test]
    async fn incremental_failure_does_not_mark_wal_clean() {
        let store = Arc::new(FailOnceStore {
            inner: MemoryStore::new(),
            fail_next: std::sync::atomic::AtomicBool::new(false),
        });
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.ensure_ns("ns1");
        state.claim("ns1", "i", 60, &["k1".into()], 0);
        state.publish("ns1", "i", &[meta("k1")], 100);
        assert!(persist_all(&state, 200).await.is_empty());
        state.publish("ns1", "i", &[meta("k2")], 300);
        store
            .fail_next
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let errs = persist_incremental_all(&state, 400).await;
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].contains("wal put status 500"), "{errs:?}");
        assert_eq!(state.persisted_wal_seq("ns1"), None);
        assert!(!state.wal_is_present("ns1"));
        // Retry succeeds and the WAL replays k2 on load.
        let errs = persist_incremental_all(&state, 450).await;
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(state.persisted_wal_seq("ns1"), Some(2));
        assert!(state.wal_is_present("ns1"));
        let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
        let map = loader.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        assert_eq!(ns.seq, 2);
        assert_eq!(ns.present_count(), 2);
        assert!(ns.objs.contains_key("k2"));
    }

    #[tokio::test]
    async fn segment_fields_persist_and_survive_wal_replay() {
        let store = Arc::new(MemoryStore::new());
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        let seg1 = "seg/ns1/aa/bb/100-i0000000000000000-job-0.seg".to_string();
        let mut m1 = meta("k1");
        m1.seg = seg1.clone();
        m1.seg_off = 0;
        m1.mac = "m1".into();
        let mut m2 = meta("k2");
        m2.xxh3 = "cd".into();
        m2.seg = seg1.clone();
        m2.seg_off = 64;
        m2.mac = "m2".into();
        state.publish("ns1", "i", &[m1, m2], 100);
        let errs = persist_all(&state, 200).await;
        assert!(errs.is_empty(), "{errs:?}");
        let seg2 = "seg/ns1/aa/bb/200-i0000000000000000-job-1.seg".to_string();
        let mut m3 = meta("k3");
        m3.xxh3 = "ef".into();
        m3.seg = seg2.clone();
        m3.seg_off = 128;
        m3.mac = "m3".into();
        state.publish("ns1", "i", &[m3], 300);
        let errs = persist_incremental_all(&state, 400).await;
        assert!(errs.is_empty(), "{errs:?}");
        let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
        {
            let map = loader.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            assert_eq!(ns.objs["k1"].seg, seg1);
            assert_eq!(ns.objs["k1"].mac, "m1");
            assert_eq!(ns.objs["k2"].seg_off, 64);
            assert_eq!(ns.objs["k2"].mac, "m2");
            assert_eq!(ns.objs["k3"].seg, seg2);
            assert_eq!(ns.objs["k3"].seg_off, 128);
            assert_eq!(ns.seg_ref_count(&seg1), 2);
            assert_eq!(ns.seg_ref_count(&seg2), 1);
        }
    }

    #[tokio::test]
    async fn temp_durability_persists_and_survives_wal_replay() {
        let store = Arc::new(MemoryStore::new());
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        let mut t1 = meta("k1");
        t1.durability = "temp".into();
        state.claim("ns1", "i", 60, &["k1".into()], 0);
        state.publish("ns1", "i", &[t1], 100);
        let errs = persist_all(&state, 200).await;
        assert!(errs.is_empty(), "{errs:?}");
        // WAL add carries the durability string and replays Temp after restart.
        let mut t2 = meta("k2");
        t2.xxh3 = "cd".into();
        t2.durability = "temp".into();
        state.publish("ns1", "i", &[t2], 300);
        let errs = persist_incremental_all(&state, 400).await;
        assert!(errs.is_empty(), "{errs:?}");
        let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
        {
            let map = loader.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            assert_eq!(ns.objs["k1"].durability, Durability::Temp);
            assert_eq!(ns.objs["k2"].durability, Durability::Temp);
            assert!(ns.temp_index.contains(&(100, "k1".to_string())));
            assert!(ns.temp_index.iter().any(|(_, k)| k == "k2"));
        }
    }

    #[tokio::test]
    async fn append_only_segments_complete_replay_and_metrics() {
        use std::sync::atomic::Ordering;
        let store = Arc::new(MemoryStore::new());
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.ensure_ns("ns1");
        state.claim("ns1", "i", 60, &["k1".into()], 0);
        state.publish("ns1", "i", &[meta("k1")], 100);
        assert!(persist_all(&state, 150).await.is_empty());
        let snap_bytes = state
            .metrics
            .snapshot_bytes_written_total
            .load(Ordering::Relaxed);
        let state_bytes = state
            .metrics
            .state_bytes_written_total
            .load(Ordering::Relaxed);
        assert!(snap_bytes > 0 && state_bytes > 0);
        assert_eq!(
            state
                .metrics
                .wal_bytes_written_total
                .load(Ordering::Relaxed),
            0
        );
        let state_id = state
            .namespaces
            .read()
            .unwrap()
            .get("ns1")
            .unwrap()
            .state_id;

        // Cycle A: seq 2 only.
        state.publish("ns1", "i", &[meta("k2")], 200);
        let w = store.write_count();
        assert!(persist_incremental_all(&state, 250).await.is_empty());
        assert_eq!(store.write_count(), w + 1);
        let key_a = wal_segment_key("kv", "ns1", state_id, 2, 2);
        let body_a = store.get_sync("meta", &key_a).unwrap().body;
        let wa = decode_wal_bytes(&body_a, "ns1").unwrap();
        assert_eq!((wa.base_seq, wa.base_state_id), (1, state_id));
        assert_eq!(wa.deltas.iter().map(|d| d.seq).collect::<Vec<_>>(), vec![2]);
        let mut total_wal_bytes = body_a.len() as u64;
        assert_eq!(
            state
                .metrics
                .wal_bytes_written_total
                .load(Ordering::Relaxed),
            total_wal_bytes
        );
        assert_eq!(
            state
                .metrics
                .snapshot_bytes_written_total
                .load(Ordering::Relaxed),
            snap_bytes,
            "incremental WAL does not rewrite snapshot"
        );
        assert_eq!(
            state
                .metrics
                .state_bytes_written_total
                .load(Ordering::Relaxed),
            state_bytes,
            "incremental WAL does not rewrite state"
        );

        // Cycle B: seq 3 (publish k3) and seq 4 (tombstone k1).
        state.publish("ns1", "i", &[meta("k3")], 300);
        assert!(state
            .namespaces
            .write()
            .unwrap()
            .get_mut("ns1")
            .unwrap()
            .tombstone("k1", 310));
        let w = store.write_count();
        assert!(persist_incremental_all(&state, 350).await.is_empty());
        assert_eq!(store.write_count(), w + 1);
        let key_b = wal_segment_key("kv", "ns1", state_id, 3, 4);
        let body_b = store.get_sync("meta", &key_b).unwrap().body;
        let wb = decode_wal_bytes(&body_b, "ns1").unwrap();
        assert_eq!(wb.base_seq, 2);
        assert_eq!(
            wb.deltas.iter().map(|d| d.seq).collect::<Vec<_>>(),
            vec![3, 4],
            "segment B carries only its own deltas, not cumulative history"
        );
        assert_eq!(
            store.get_sync("meta", &key_a).unwrap().body,
            body_a,
            "older segment is not rewritten"
        );
        total_wal_bytes += body_b.len() as u64;
        assert_eq!(
            state
                .metrics
                .wal_bytes_written_total
                .load(Ordering::Relaxed),
            total_wal_bytes
        );

        // Cycle C: no new delta -> no WAL PUT.
        let w_skip = store.write_count();
        assert!(persist_incremental_all(&state, 400).await.is_empty());
        assert_eq!(store.write_count(), w_skip);
        assert_eq!(wal_segment_keys(&store, "kv", "ns1").len(), 2);

        // Cycle D: seq 5 only.
        state.publish("ns1", "i", &[meta("k4")], 450);
        assert!(persist_incremental_all(&state, 500).await.is_empty());
        let key_d = wal_segment_key("kv", "ns1", state_id, 5, 5);
        let body_d = store.get_sync("meta", &key_d).unwrap().body;
        let wd = decode_wal_bytes(&body_d, "ns1").unwrap();
        assert_eq!(wd.deltas.iter().map(|d| d.seq).collect::<Vec<_>>(), vec![5]);
        total_wal_bytes += body_d.len() as u64;
        assert_eq!(
            wal_segment_keys(&store, "kv", "ns1"),
            vec![key_a.clone(), key_b.clone(), key_d.clone()]
        );
        assert_eq!(
            state
                .metrics
                .wal_bytes_written_total
                .load(Ordering::Relaxed),
            total_wal_bytes,
            "total WAL bytes equal the three small segments, not cumulative rewrites"
        );
        assert_eq!(state.persisted_wal_seq("ns1"), Some(5));

        // Restart replays base state + all three segments in order.
        let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
        {
            let map = loader.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            assert_eq!(ns.seq, 5);
            assert_eq!(ns.present_count(), 3);
            assert!(ns.present_keys.contains("k2"));
            assert!(ns.present_keys.contains("k3"));
            assert!(ns.present_keys.contains("k4"));
            assert!(!ns.present_keys.contains("k1"));
            assert!(matches!(
                ns.objs.get("k1").unwrap().state,
                ObjState::Tomb { .. }
            ));
            assert!(ns.leaf_index.iter().any(|(_, _, k)| k == "k4"));
            assert_eq!(ns.log.len(), 5, "base log + 4 replayed deltas");
            assert!(ns.snapshot.is_none());
        }
        assert_eq!(loader.persisted_state_seq("ns1"), Some(1));
        assert_eq!(loader.persisted_wal_seq("ns1"), Some(5));
        assert!(loader.wal_is_present("ns1"));

        // load_state supports multiple segments too.
        let store_dyn: Arc<dyn ObjectStore> = store.clone();
        let via_helper = load_state(&store_dyn, "meta", "kv", "ns1").await.unwrap();
        assert_eq!(via_helper.seq, 5);
        assert_eq!(via_helper.present_count(), 3);
        assert!(via_helper.objs.contains_key("k4"));
        assert!(matches!(
            via_helper.objs.get("k1").unwrap().state,
            ObjState::Tomb { .. }
        ));

        // Full persist cleans all segments; reload replays nothing.
        let w_full = store.write_count();
        assert!(persist_all(&loader, 600).await.is_empty());
        assert_eq!(store.write_count(), w_full + 2, "snapshot + state only");
        assert!(wal_segment_keys(&store, "kv", "ns1").is_empty());
        let loader2 = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader2).await.unwrap(), 1);
        {
            let map = loader2.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            assert_eq!(ns.seq, 5);
            assert_eq!(ns.present_count(), 3);
        }
        assert_eq!(loader2.persisted_state_seq("ns1"), Some(5));
        assert_eq!(loader2.persisted_wal_seq("ns1"), None);
    }

    #[tokio::test]
    async fn legacy_wal_latest_replayed_only_without_segments() {
        let store = Arc::new(MemoryStore::new());
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.ensure_ns("ns1");
        state.claim("ns1", "i", 60, &["k1".into()], 0);
        state.publish("ns1", "i", &[meta("k1")], 100);
        assert!(persist_all(&state, 150).await.is_empty());
        let state_id = state
            .namespaces
            .read()
            .unwrap()
            .get("ns1")
            .unwrap()
            .state_id;

        // Legacy single WAL object with no wal/ segments replays as before.
        let legacy = PersistedWal {
            base_seq: 1,
            base_state_id: state_id,
            deltas: vec![delta(2, "k2")],
        };
        store.put_sync(
            "meta",
            &wal_key("kv", "ns1"),
            encode_zstd_json(&legacy).unwrap(),
            Default::default(),
        );
        let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
        {
            let map = loader.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            assert_eq!(ns.seq, 2);
            assert_eq!(ns.present_count(), 2);
            assert!(ns.objs.contains_key("k2"));
        }
        assert_eq!(loader.persisted_wal_seq("ns1"), Some(2));

        // With wal/ segments present the legacy key is ignored.
        let ghost_legacy = PersistedWal {
            base_seq: 1,
            base_state_id: state_id,
            deltas: vec![delta(2, "ghost")],
        };
        store.put_sync(
            "meta",
            &wal_key("kv", "ns1"),
            encode_zstd_json(&ghost_legacy).unwrap(),
            Default::default(),
        );
        put_segment(
            &store,
            "kv",
            "ns1",
            state_id,
            1,
            state_id,
            vec![delta(2, "k3")],
        );
        let loader2 = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader2).await.unwrap(), 1);
        {
            let map = loader2.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            assert_eq!(ns.seq, 2);
            assert!(ns.objs.contains_key("k3"));
            assert!(!ns.objs.contains_key("ghost"));
        }
    }

    #[tokio::test]
    async fn segment_corruption_gap_mismatch_stale_and_overlap() {
        let store = Arc::new(MemoryStore::new());
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.ensure_ns("ns1");
        state.claim("ns1", "i", 60, &["k1".into()], 0);
        state.publish("ns1", "i", &[meta("k1")], 100);
        assert!(persist_all(&state, 150).await.is_empty());
        let state_id = state
            .namespaces
            .read()
            .unwrap()
            .get("ns1")
            .unwrap()
            .state_id;

        // 1) [2-2] valid, [3-3] corrupt, [4-4] valid: apply prefix and stop.
        put_segment(
            &store,
            "kv",
            "ns1",
            state_id,
            1,
            state_id,
            vec![delta(2, "k2")],
        );
        let seg3 = wal_segment_key("kv", "ns1", state_id, 3, 3);
        store.put_sync("meta", &seg3, b"not-zstd".to_vec(), Default::default());
        put_segment(
            &store,
            "kv",
            "ns1",
            state_id,
            3,
            state_id,
            vec![delta(4, "k4")],
        );
        let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
        {
            let map = loader.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            assert_eq!(ns.seq, 2, "valid prefix kept, corrupt segment stops replay");
            assert_eq!(ns.present_count(), 2);
            assert!(ns.objs.contains_key("k2"));
            assert!(!ns.objs.contains_key("k4"));
        }
        assert_eq!(loader.persisted_state_seq("ns1"), Some(1));
        assert_eq!(loader.persisted_wal_seq("ns1"), Some(2));

        // 2) Gap: [4-4] alone after [2-2] stops at the gap.
        store.delete_sync("meta", &[seg3]);
        let loader2 = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader2).await.unwrap(), 1);
        {
            let map = loader2.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            assert_eq!(ns.seq, 2);
            assert!(ns.objs.contains_key("k2"));
            assert!(!ns.objs.contains_key("k4"));
        }

        // 3) base_state_id mismatch is ignored (no replay).
        store.delete_sync(
            "meta",
            &[
                wal_segment_key("kv", "ns1", state_id, 2, 2),
                wal_segment_key("kv", "ns1", state_id, 4, 4),
            ],
        );
        put_segment(
            &store,
            "kv",
            "ns1",
            state_id,
            1,
            state_id ^ 0xFF,
            vec![delta(2, "ghost")],
        );
        let loader3 = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader3).await.unwrap(), 1);
        {
            let map = loader3.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            assert_eq!(ns.seq, 1);
            assert!(!ns.objs.contains_key("ghost"));
            assert_eq!(ns.present_count(), 1);
        }

        // 4) Stale segment (last_seq <= state.seq) skipped without error.
        store.delete_sync("meta", &[wal_segment_key("kv", "ns1", state_id, 2, 2)]);
        store.put_sync(
            "meta",
            &wal_segment_key("kv", "ns1", state_id, 1, 1),
            b"junk-stale".to_vec(),
            Default::default(),
        );
        let loader4 = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader4).await.unwrap(), 1);
        assert_eq!(
            loader4.namespaces.read().unwrap().get("ns1").unwrap().seq,
            1
        );

        // 5) Key range disagrees with payload: stop before applying.
        store.delete_sync("meta", &[wal_segment_key("kv", "ns1", state_id, 1, 1)]);
        let mismatch_key = wal_segment_key("kv", "ns1", state_id, 2, 3);
        let mismatch_wal = PersistedWal {
            base_seq: 1,
            base_state_id: state_id,
            deltas: vec![delta(2, "k2")],
        };
        store.put_sync(
            "meta",
            &mismatch_key,
            encode_zstd_json(&mismatch_wal).unwrap(),
            Default::default(),
        );
        let loader5 = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader5).await.unwrap(), 1);
        {
            let map = loader5.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            assert_eq!(ns.seq, 1);
            assert!(!ns.objs.contains_key("k2"));
        }

        // 6) Overlapping retry segments [2-2] then [2-3] replay suffix.
        store.delete_sync("meta", &[mismatch_key]);
        put_segment(
            &store,
            "kv",
            "ns1",
            state_id,
            1,
            state_id,
            vec![delta(2, "k2")],
        );
        put_segment(
            &store,
            "kv",
            "ns1",
            state_id,
            1,
            state_id,
            vec![delta(2, "k2"), delta(3, "k3")],
        );
        let loader6 = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader6).await.unwrap(), 1);
        {
            let map = loader6.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            assert_eq!(ns.seq, 3);
            assert_eq!(ns.present_count(), 3);
            assert!(ns.objs.contains_key("k2"));
            assert!(ns.objs.contains_key("k3"));
        }
        assert_eq!(loader6.persisted_wal_seq("ns1"), Some(3));
    }

    struct WalListFailStore {
        inner: Arc<MemoryStore>,
    }

    #[async_trait::async_trait]
    impl ObjectStore for WalListFailStore {
        async fn get(
            &self,
            bucket: &str,
            key: &str,
        ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
            self.inner.get(bucket, key).await
        }
        async fn put(
            &self,
            bucket: &str,
            key: &str,
            body: &[u8],
            meta: &std::collections::BTreeMap<String, String>,
        ) -> Result<kvs3_common::s3::PutObjectResult, kvs3_common::s3::StoreError> {
            self.inner.put(bucket, key, body, meta).await
        }
        async fn head(
            &self,
            bucket: &str,
            key: &str,
        ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
            self.inner.head(bucket, key).await
        }
        async fn delete_objects(
            &self,
            bucket: &str,
            keys: &[String],
        ) -> Result<kvs3_common::s3::DeleteResult, kvs3_common::s3::StoreError> {
            self.inner.delete_objects(bucket, keys).await
        }
        async fn list(
            &self,
            bucket: &str,
            prefix: Option<&str>,
            max_keys: Option<u32>,
            token: Option<&str>,
        ) -> Result<kvs3_common::s3::ListResult, kvs3_common::s3::StoreError> {
            if prefix.map(|p| p.contains("/wal/")).unwrap_or(false) {
                return Err(kvs3_common::s3::StoreError::Http(
                    "wal list unavailable".into(),
                ));
            }
            self.inner.list(bucket, prefix, max_keys, token).await
        }
    }

    #[tokio::test]
    async fn wal_list_failure_uses_base_state() {
        let store = Arc::new(MemoryStore::new());
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.ensure_ns("ns1");
        state.claim("ns1", "i", 60, &["k1".into()], 0);
        state.publish("ns1", "i", &[meta("k1")], 100);
        assert!(persist_all(&state, 150).await.is_empty());
        state.publish("ns1", "i", &[meta("k2")], 200);
        assert!(persist_incremental_all(&state, 250).await.is_empty());

        let wrapped: Arc<dyn ObjectStore> = Arc::new(WalListFailStore {
            inner: store.clone(),
        });
        let loader = Arc::new(KvcatState::new(cfg(), Some(wrapped.clone())));
        assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
        {
            let map = loader.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            assert_eq!(ns.seq, 1, "LIST failure falls back to base state only");
            assert!(!ns.objs.contains_key("k2"));
            assert_eq!(ns.present_count(), 1);
        }
        assert_eq!(loader.persisted_state_seq("ns1"), Some(1));
        assert_eq!(loader.persisted_wal_seq("ns1"), None);
        let via_helper = load_state(&wrapped, "meta", "kv", "ns1").await.unwrap();
        assert_eq!(via_helper.seq, 1);
        assert!(!via_helper.objs.contains_key("k2"));
    }

    #[tokio::test]
    async fn failed_wal_retry_after_growth_writes_covering_segment() {
        let store = Arc::new(FailOnceStore {
            inner: MemoryStore::new(),
            fail_next: std::sync::atomic::AtomicBool::new(false),
        });
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.ensure_ns("ns1");
        state.claim("ns1", "i", 60, &["k1".into()], 0);
        state.publish("ns1", "i", &[meta("k1")], 100);
        assert!(persist_all(&state, 150).await.is_empty());
        state.publish("ns1", "i", &[meta("k2")], 200);
        store
            .fail_next
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let errs = persist_incremental_all(&state, 250).await;
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert_eq!(state.persisted_wal_seq("ns1"), None);
        // Another delta arrives before the retry: the retry starts from the
        // same un-persisted wal_seq and writes one covering segment [2-3].
        state.publish("ns1", "i", &[meta("k3")], 300);
        assert!(persist_incremental_all(&state, 350).await.is_empty());
        let state_id = state
            .namespaces
            .read()
            .unwrap()
            .get("ns1")
            .unwrap()
            .state_id;
        let key = wal_segment_key("kv", "ns1", state_id, 2, 3);
        let obj = store.inner.get_sync("meta", &key).unwrap();
        let wal = decode_wal_bytes(&obj.body, "ns1").unwrap();
        assert_eq!(wal.base_seq, 1);
        assert_eq!(
            wal.deltas.iter().map(|d| d.seq).collect::<Vec<_>>(),
            vec![2, 3]
        );
        let loader = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
        let map = loader.namespaces.read().unwrap();
        let ns = map.get("ns1").unwrap();
        assert_eq!(ns.seq, 3);
        assert_eq!(ns.present_count(), 3);
    }

    struct DeleteFailStore {
        inner: Arc<MemoryStore>,
    }

    #[async_trait::async_trait]
    impl ObjectStore for DeleteFailStore {
        async fn get(
            &self,
            bucket: &str,
            key: &str,
        ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
            self.inner.get(bucket, key).await
        }
        async fn put(
            &self,
            bucket: &str,
            key: &str,
            body: &[u8],
            meta: &std::collections::BTreeMap<String, String>,
        ) -> Result<kvs3_common::s3::PutObjectResult, kvs3_common::s3::StoreError> {
            self.inner.put(bucket, key, body, meta).await
        }
        async fn head(
            &self,
            bucket: &str,
            key: &str,
        ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
            self.inner.head(bucket, key).await
        }
        async fn delete_objects(
            &self,
            _bucket: &str,
            _keys: &[String],
        ) -> Result<kvs3_common::s3::DeleteResult, kvs3_common::s3::StoreError> {
            Err(kvs3_common::s3::StoreError::Http("delete down".into()))
        }
        async fn list(
            &self,
            bucket: &str,
            prefix: Option<&str>,
            max_keys: Option<u32>,
            token: Option<&str>,
        ) -> Result<kvs3_common::s3::ListResult, kvs3_common::s3::StoreError> {
            self.inner.list(bucket, prefix, max_keys, token).await
        }
    }

    #[tokio::test]
    async fn full_persist_cleans_legacy_and_segments_even_if_delete_fails() {
        // Success path deletes both wal/ segments and legacy wal-latest.zst.
        let store = Arc::new(MemoryStore::new());
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.ensure_ns("ns1");
        state.claim("ns1", "i", 60, &["k1".into()], 0);
        state.publish("ns1", "i", &[meta("k1")], 100);
        assert!(persist_all(&state, 150).await.is_empty());
        state.publish("ns1", "i", &[meta("k2")], 200);
        assert!(persist_incremental_all(&state, 250).await.is_empty());
        let state_id = state
            .namespaces
            .read()
            .unwrap()
            .get("ns1")
            .unwrap()
            .state_id;
        let seg = wal_segment_key("kv", "ns1", state_id, 2, 2);
        store.put_sync(
            "meta",
            &wal_key("kv", "ns1"),
            b"legacy-leftover".to_vec(),
            Default::default(),
        );
        let w = store.write_count();
        assert!(persist_all(&state, 300).await.is_empty());
        assert_eq!(store.write_count(), w + 2, "snapshot + state only");
        assert!(store.get_sync("meta", &seg).is_none());
        assert!(store.get_sync("meta", &wal_key("kv", "ns1")).is_none());
        assert!(wal_segment_keys(&store, "kv", "ns1").is_empty());

        // Delete failure is best-effort: full persist still succeeds and marks
        // state clean; stale surviving segments are ignored on reload.
        let inner = Arc::new(MemoryStore::new());
        let fail_store = Arc::new(DeleteFailStore {
            inner: inner.clone(),
        });
        let state2 = Arc::new(KvcatState::new(cfg(), Some(fail_store.clone())));
        state2.ensure_ns("ns1");
        state2.claim("ns1", "i", 60, &["k1".into()], 0);
        state2.publish("ns1", "i", &[meta("k1")], 100);
        assert!(persist_all(&state2, 150).await.is_empty());
        state2.publish("ns1", "i", &[meta("k2")], 200);
        assert!(persist_incremental_all(&state2, 250).await.is_empty());
        let errs = persist_all(&state2, 300).await;
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(state2.persisted_state_seq("ns1"), Some(2));
        assert_eq!(state2.persisted_wal_seq("ns1"), None);
        let state_id2 = state2
            .namespaces
            .read()
            .unwrap()
            .get("ns1")
            .unwrap()
            .state_id;
        let seg2 = wal_segment_key("kv", "ns1", state_id2, 2, 2);
        assert!(
            inner.get_sync("meta", &seg2).is_some(),
            "delete failed so segment remains on disk"
        );
        let loader = Arc::new(KvcatState::new(cfg(), Some(inner.clone())));
        assert_eq!(load_all_persisted_checked(&loader).await.unwrap(), 1);
        {
            let map = loader.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            assert_eq!(ns.seq, 2);
            assert_eq!(ns.present_count(), 2);
            assert!(ns.objs.contains_key("k2"));
        }
    }

    #[tokio::test]
    async fn slim_state_writes_empty_fields_and_bounded_log() {
        let store = Arc::new(MemoryStore::new());
        let state = Arc::new(KvcatState::new(cfg(), Some(store)));
        state.ensure_ns("ns1");
        state.claim("ns1", "i", 60, &["k1".into()], 0);
        state.publish("ns1", "i", &[meta("k1")], 100);
        {
            let mut map = state.namespaces.write().unwrap();
            let st = map.get_mut("ns1").unwrap();
            for i in 0..8100 {
                st.append_delta(vec![], vec![format!("x{i}")]);
            }
        }
        let map = state.namespaces.read().unwrap();
        let st = map.get("ns1").unwrap();
        let view = PersistedNsState::from_ns(st);
        assert!(view.claims.is_empty());
        assert!(view.frontier.is_empty());
        assert!(view.child_count.is_empty());
        assert!(view.snapshot.is_none());
        let changes: usize = view
            .log
            .iter()
            .map(|d| d.adds.len() + d.removes.len())
            .sum();
        assert!(changes <= 8000, "changes={changes}");
        assert!(!view.objs.is_empty());
        // Fields are still present and serializable for HEAD readers.
        let j = serde_json::to_value(&view).unwrap();
        assert_eq!(j["claims"], serde_json::json!({}));
        assert_eq!(j["frontier"], serde_json::json!({}));
        assert_eq!(j["child_count"], serde_json::json!({}));
        assert!(j["snapshot"].is_null());
    }

    #[tokio::test]
    async fn bytes_metrics_count_only_successful_puts() {
        use std::sync::atomic::Ordering;
        let store = Arc::new(FailOnceStore {
            inner: MemoryStore::new(),
            fail_next: std::sync::atomic::AtomicBool::new(false),
        });
        let state = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        state.ensure_ns("ns1");
        state.claim("ns1", "i", 60, &["k1".into()], 0);
        state.publish("ns1", "i", &[meta("k1")], 100);

        // Failed state PUT does not count.
        store
            .fail_next
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(persist_state(&state, "ns1").await.is_err());
        assert_eq!(
            state
                .metrics
                .state_bytes_written_total
                .load(Ordering::Relaxed),
            0
        );
        persist_state(&state, "ns1").await.unwrap();
        let state_bytes = state
            .metrics
            .state_bytes_written_total
            .load(Ordering::Relaxed);
        let state_body_len = store
            .inner
            .get_sync("meta", &state_key("kv", "ns1"))
            .unwrap()
            .body
            .len();
        assert_eq!(state_bytes, state_body_len as u64);

        // Failed snapshot PUT does not count.
        store
            .fail_next
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(persist_snapshot(&state, "ns1", 110).await.is_err());
        assert_eq!(
            state
                .metrics
                .snapshot_bytes_written_total
                .load(Ordering::Relaxed),
            0
        );
        persist_snapshot(&state, "ns1", 120).await.unwrap();
        let snap_bytes = state
            .metrics
            .snapshot_bytes_written_total
            .load(Ordering::Relaxed);
        let snap_body_len = store
            .inner
            .get_sync("meta", &snap_key("kv", "ns1"))
            .unwrap()
            .body
            .len();
        assert_eq!(snap_bytes, snap_body_len as u64);

        // Failed WAL PUT does not count; successful PUT counts body bytes.
        state.publish("ns1", "i", &[meta("k2")], 200);
        store
            .fail_next
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(persist_incremental_all(&state, 250).await.len(), 1);
        assert_eq!(
            state
                .metrics
                .wal_bytes_written_total
                .load(Ordering::Relaxed),
            0
        );
        assert!(persist_incremental_all(&state, 260).await.is_empty());
        let state_id = state
            .namespaces
            .read()
            .unwrap()
            .get("ns1")
            .unwrap()
            .state_id;
        let seg_body_len = store
            .inner
            .get_sync("meta", &wal_segment_key("kv", "ns1", state_id, 2, 2))
            .unwrap()
            .body
            .len();
        assert_eq!(
            state
                .metrics
                .wal_bytes_written_total
                .load(Ordering::Relaxed),
            seg_body_len as u64
        );
        // State/snapshot counters did not move during incremental writes.
        assert_eq!(
            state
                .metrics
                .state_bytes_written_total
                .load(Ordering::Relaxed),
            state_bytes
        );
        assert_eq!(
            state
                .metrics
                .snapshot_bytes_written_total
                .load(Ordering::Relaxed),
            snap_bytes
        );
    }
}
