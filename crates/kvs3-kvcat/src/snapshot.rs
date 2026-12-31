use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use kvs3_common::key::{deletable_meta_key, DeletableKey};
use kvs3_common::ns::Descriptor;
use kvs3_common::proto::{Delta, Snapshot};
use kvs3_common::s3::{CallOpts, CondPut, GetObject, ListResult, ObjectStore, StoreError};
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
        sign_window: None,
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
        sign_window: None,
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
            crate::logging::emit_auto(
                "error",
                format!("kvs3-kvcat warning: WAL decode for ns {ns} failed: {e}; ignoring WAL"),
            );
            return None;
        }
    };
    match serde_json::from_slice(&raw) {
        Ok(w) => Some(w),
        Err(e) => {
            crate::logging::emit_auto(
                "error",
                format!("kvs3-kvcat warning: WAL parse for ns {ns} failed: {e}; ignoring WAL"),
            );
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
    persist_state_inner(state, ns).await?;
    if state.cfg.parsed_features.state_format != "v1" {
        persist_v2_ns(state, ns, now_ms).await?;
    }
    Ok(())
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
                crate::logging::emit_auto("warn", format!(
                    "kvs3-kvcat warning: WAL cleanup list for ns {ns} status {}; leaving WAL objects for retry",
                    res.status
                ));
                return;
            }
            Err(e) => {
                crate::logging::emit_auto("error", format!(
                    "kvs3-kvcat warning: WAL cleanup list for ns {ns} failed: {e}; leaving WAL objects for retry"
                ));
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
            crate::logging::emit_auto("error", format!(
                "kvs3-kvcat warning: WAL cleanup delete for ns {ns} left {failed} object(s) for retry"
            ));
        }
    }
}

async fn conditional_state_put(
    state: &KvcatState,
    store: &Arc<dyn ObjectStore>,
    ns: &str,
    key: &str,
    body: &[u8],
    opts: &CallOpts,
) -> Result<(), String> {
    let meta = Default::default();
    let etag = state.state_etag(ns);
    let res = match &etag {
        Some(e) => {
            store
                .put_if_match(&state.cfg.kvcat_meta_bucket, key, body, &meta, e, opts)
                .await
        }
        None => {
            store
                .put_if_absent(&state.cfg.kvcat_meta_bucket, key, body, &meta, opts)
                .await
        }
    };
    match res {
        Ok(CondPut::Written { etag }) => {
            state.mark_state_etag(ns, &etag);
            Ok(())
        }
        Ok(CondPut::Conflict) => {
            state.metrics.persist_inc("v1_state", "conflict");
            Err(format!("state conditional conflict for ns {ns}"))
        }
        Ok(CondPut::Missing) => {
            state.metrics.persist_inc("v1_state", "missing");
            state.clear_state_etag(ns);
            let r = store
                .put_if_absent(&state.cfg.kvcat_meta_bucket, key, body, &meta, opts)
                .await;
            match r {
                Ok(CondPut::Written { etag }) => {
                    state.mark_state_etag(ns, &etag);
                    Ok(())
                }
                _ => Err(format!("state missing retry failed for ns {ns}")),
            }
        }
        Err(StoreError::Unsupported(_)) => {
            let resp = state
                .s3_timeout(store.put_opts(&state.cfg.kvcat_meta_bucket, key, body, &meta, opts))
                .await
                .map_err(|e| e.to_string())?;
            if resp.status == 200 {
                if let Some(e) = resp.etag {
                    state.mark_state_etag(ns, &e);
                }
                Ok(())
            } else {
                Err(format!("state put status {}", resp.status))
            }
        }
        Err(e) => Err(e.to_string()),
    }
}

async fn conditional_wal_put(
    state: &KvcatState,
    store: &Arc<dyn ObjectStore>,
    key: &str,
    body: &[u8],
    opts: &CallOpts,
) -> Result<(), String> {
    let meta = Default::default();
    let mb = &state.cfg.kvcat_meta_bucket;
    match store.put_if_absent(mb, key, body, &meta, opts).await {
        Ok(CondPut::Written { .. }) => Ok(()),
        Ok(CondPut::Conflict) => {
            // Retried request may already have taken effect: read back and
            // compare bytes.
            match state.s3_timeout(store.get_opts(mb, key, opts)).await {
                Ok(g) if g.status == 200 && g.body == body => Ok(()),
                Ok(g) => Err(format!("WAL position occupied (status {})", g.status)),
                Err(e) => Err(e.to_string()),
            }
        }
        Ok(CondPut::Missing) => Err("WAL put_if_absent missing".into()),
        Err(StoreError::Unsupported(_)) => {
            let resp = state
                .s3_timeout(store.put_opts(mb, key, body, &meta, opts))
                .await
                .map_err(|e| e.to_string())?;
            if resp.status == 200 {
                Ok(())
            } else {
                Err(format!("wal put status {}", resp.status))
            }
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Full state-latest persist (caller must hold `persist_lock`). After the
/// state PUT succeeds, all WAL segments and the legacy `wal-latest.zst` are
/// deleted (best-effort) so the new base state replaces the WAL.
pub(crate) async fn persist_state_inner(state: &KvcatState, ns: &str) -> Result<(), String> {
    persist_state_inner_impl(state, ns, true).await
}

/// Persist state for a GC delete intent: same conditional state put, but leave
/// v1 WAL objects untouched (no delete calls before the S3 DELETE).
pub(crate) async fn persist_state_intent(state: &KvcatState, ns: &str) -> Result<(), String> {
    persist_state_inner_impl(state, ns, false).await
}

async fn persist_state_inner_impl(
    state: &KvcatState,
    ns: &str,
    cleanup_wal: bool,
) -> Result<(), String> {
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
        crate::logging::emit_auto(
            "warn",
            format!(
                "v1_state_near_head_limit ns={ns} bytes={} limit={}",
                compressed.len(),
                STATE_WARN_BYTES
            ),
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
    let skey = state_key(&state.cfg.s3_bucket, ns);
    if let Err(e) = conditional_state_put(state, &store, ns, &skey, &compressed, &opts).await {
        state.metrics.persist_inc("v1_state", "error");
        return Err(e);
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
    if cleanup_wal {
        cleanup_wal_objects(state, &store, ns).await;
        state.mark_wal_cleared(ns);
    }
    Ok(())
}

/// CP-10/CP-11: mirror or persist a namespace into v2 shards/MANIFEST.
pub async fn persist_v2_ns(state: &KvcatState, ns: &str, now_ms: u64) -> Result<(), String> {
    let Some(store) = state.store.clone() else {
        return Ok(());
    };
    let (recs, row_bytes) = {
        let map = state.namespaces.read().unwrap();
        let st = map.get(ns).ok_or_else(|| format!("unknown ns {ns}"))?;
        let configured = state
            .ns_meta
            .read()
            .unwrap()
            .get(ns)
            .map(|m| m.row_bytes.load(std::sync::atomic::Ordering::Relaxed))
            .unwrap_or(0);
        let avg = st.present_bytes.checked_div(st.present_count).unwrap_or(0);
        let rb = if configured > 0 { configured } else { avg };
        (
            crate::persist2::runtime::ns_state_to_recs(st),
            if rb > 0 { rb } else { 128 },
        )
    };
    let epoch = state
        .lease_state
        .epoch()
        .max(state.timeline.load(std::sync::atomic::Ordering::Relaxed))
        .max(1);
    let create_role = if state.cfg.parsed_features.state_format == "shadow" {
        "shadow"
    } else {
        "primary"
    };
    let mut rt = crate::persist2::runtime::V2Runtime::open_with_role(
        store,
        &state.cfg.kvcat_meta_bucket,
        &state.cfg.s3_bucket,
        ns,
        epoch,
        now_ms,
        row_bytes,
        create_role,
    )
    .await?;
    if state.cfg.parsed_features.state_format == "shadow" && rt.manifest.role == "primary" {
        return Err(format!(
            "ns {ns}: MANIFEST role=primary while state_format=shadow; refusing shadow write"
        ));
    }
    let mut shards: Vec<Vec<crate::persist2::format::ObjRec>> = vec![Vec::new(); 256];
    for r in recs {
        shards[r.key[0] as usize].push(r);
    }
    for list in shards.iter_mut() {
        list.sort_by_key(|a| a.key);
    }
    let base = {
        let map = state.namespaces.read().unwrap();
        map.get(ns).map(|s| s.seq).unwrap_or(0)
    };
    rt.manifest
        .shards
        .resize(256, crate::persist2::format::ShardRec::default());
    let prev_hashes: Option<Vec<u64>> = state.v2_shard_hashes.lock().unwrap().get(ns).cloned();
    let mut new_hashes: Vec<u64> = vec![0; 256];
    let mut changed = false;
    for (shard, list) in shards.iter().enumerate() {
        if list.is_empty() {
            new_hashes[shard] = 0;
            let prev = rt.manifest.shards[shard].clone();
            let desired = crate::persist2::format::ShardRec {
                e: rt.manifest.writer_epoch,
                s: base,
                n: 0,
                l: 0,
                c: 0,
            };
            let already_cleared = prev.n == 0 && prev.l == 0 && prev.c == 0;
            // Clear stale checkpoint refs; keep already-cleared shards stable
            // (including those written by rewrite_v2_truncated) so idle ticks
            // do not bump MANIFEST generation.
            if !already_cleared || ((prev.e != 0 || prev.s != 0) && prev != desired) {
                rt.manifest.shards[shard] = desired;
                changed = true;
            }
            continue;
        }
        new_hashes[shard] = rec_shard_hash(list);
        let unchanged = prev_hashes
            .as_ref()
            .map(|h| h.get(shard) == Some(&new_hashes[shard]) && rt.manifest.shards[shard].n > 0)
            .unwrap_or(false);
        if unchanged {
            continue;
        }
        rt.checkpoint_shard_deferred(shard as u8, list, base, now_ms)
            .await?;
        changed = true;
    }
    if rt.manifest.row_bytes != row_bytes {
        rt.manifest.row_bytes = row_bytes;
        changed = true;
    }
    if changed {
        rt.commit_manifest(now_ms).await?;
    }
    state
        .v2_shard_hashes
        .lock()
        .unwrap()
        .insert(ns.to_string(), new_hashes);
    // Records covered by this checkpoint no longer need WAL replay.
    {
        let mut journals = state.v2_journal.lock().unwrap();
        if journals
            .get(ns)
            .map(|j| j.last_seq <= base)
            .unwrap_or(false)
        {
            journals.remove(ns);
        }
    }
    Ok(())
}

/// CP-10: flush queued v2/shadow WAL records for one namespace. Records are
/// durable before the caller returns (or remain queued on error for retry).
pub async fn flush_v2_journal_ns(state: &KvcatState, ns: &str, now_ms: u64) -> Result<(), String> {
    if state.cfg.parsed_features.state_format == "v1" {
        return Ok(());
    }
    let Some(store) = state.store.clone() else {
        return Ok(());
    };
    let mut journal = {
        let mut journals = state.v2_journal.lock().unwrap();
        match journals.remove(ns) {
            Some(j) if !j.is_empty() => j,
            _ => return Ok(()),
        }
    };
    let epoch = state
        .lease_state
        .epoch()
        .max(state.timeline.load(std::sync::atomic::Ordering::Relaxed))
        .max(1);
    let create_role = if state.cfg.parsed_features.state_format == "shadow" {
        "shadow"
    } else {
        "primary"
    };
    let res = async {
        let mut rt = crate::persist2::runtime::V2Runtime::open_with_role(
            store,
            &state.cfg.kvcat_meta_bucket,
            &state.cfg.s3_bucket,
            ns,
            epoch,
            now_ms,
            128,
            create_role,
        )
        .await?;
        if state.cfg.parsed_features.state_format == "shadow" && rt.manifest.role == "primary" {
            return Err(format!(
                "ns {ns}: MANIFEST role=primary while state_format=shadow; refusing shadow WAL"
            ));
        }
        let t0 = std::time::Instant::now();
        rt.flush_journal(&mut journal, now_ms).await?;
        state.metrics.wal_flush_seconds.observe(t0.elapsed());
        Ok::<(), String>(())
    }
    .await;
    if let Err(e) = res {
        // Put unflushed records back in front of newer journal entries.
        let mut journals = state.v2_journal.lock().unwrap();
        let entry = journals.entry(ns.to_string()).or_default();
        let newer = std::mem::take(&mut entry.records);
        entry.records = journal.records;
        entry.records.extend(newer);
        entry.bytes = entry.records.iter().map(|r| r.payload.len() + 20).sum();
        entry.first_seq = entry.records.first().map(|r| r.seq).unwrap_or(0);
        entry.last_seq = entry.records.iter().map(|r| r.seq).max().unwrap_or(0);
        return Err(e);
    }
    Ok(())
}

/// Flush every namespace whose WAL journal has pending records.
pub async fn flush_v2_journals(state: &KvcatState, now_ms: u64) -> Vec<String> {
    if state.cfg.parsed_features.state_format == "v1" {
        return Vec::new();
    }
    let namespaces: Vec<String> = state.v2_journal.lock().unwrap().keys().cloned().collect();
    let mut errors = Vec::new();
    for ns in namespaces {
        if let Err(e) = flush_v2_journal_ns(state, &ns, now_ms).await {
            errors.push(format!("wal/{ns}: {e}"));
        }
    }
    errors
}

fn rec_shard_hash(recs: &[crate::persist2::format::ObjRec]) -> u64 {
    let mut buf = Vec::new();
    for r in recs {
        buf.extend_from_slice(&r.encode());
        buf.extend_from_slice(&(r.ext_seg.len() as u32).to_le_bytes());
        buf.extend_from_slice(r.ext_seg.as_bytes());
        buf.extend_from_slice(&r.ext_seg_off.to_le_bytes());
        buf.extend_from_slice(&(r.ext_mac.len() as u32).to_le_bytes());
        buf.extend_from_slice(r.ext_mac.as_bytes());
    }
    kvs3_common::xxh3::xxh3_u64(&buf)
}

/// CP-11 §5: after a truncated v2 recovery, rewrite every shard under a new
/// timeline with fork_seq=0 and a fresh MANIFEST commit while the namespace is
/// ReadOnly. Returns Ok when v1 persistence owns the namespace.
pub async fn rewrite_v2_truncated(state: &KvcatState, ns: &str, now_ms: u64) -> Result<(), String> {
    if state.cfg.parsed_features.state_format == "v1" {
        return Ok(());
    }
    let Some(store) = state.store.clone() else {
        return Ok(());
    };
    let (recs, row_bytes, seq) = {
        let map = state.namespaces.read().unwrap();
        let st = map.get(ns).ok_or_else(|| format!("unknown ns {ns}"))?;
        let configured = state
            .ns_meta
            .read()
            .unwrap()
            .get(ns)
            .map(|m| m.row_bytes.load(std::sync::atomic::Ordering::Relaxed))
            .unwrap_or(0);
        let avg = st.present_bytes.checked_div(st.present_count).unwrap_or(0);
        let rb = if configured > 0 { configured } else { avg };
        (
            crate::persist2::runtime::ns_state_to_recs(st),
            if rb > 0 { rb } else { 128 },
            st.seq,
        )
    };
    let base_epoch = state
        .lease_state
        .epoch()
        .max(state.timeline.load(std::sync::atomic::Ordering::Relaxed))
        .max(1);
    let create_role = if state.cfg.parsed_features.state_format == "shadow" {
        "shadow"
    } else {
        "primary"
    };
    let mut rt = crate::persist2::runtime::V2Runtime::open_with_role(
        store,
        &state.cfg.kvcat_meta_bucket,
        &state.cfg.s3_bucket,
        ns,
        base_epoch,
        now_ms,
        row_bytes,
        create_role,
    )
    .await?;
    if state.cfg.parsed_features.state_format == "shadow" && rt.manifest.role == "primary" {
        return Err(format!(
            "ns {ns}: MANIFEST role=primary while state_format=shadow; refusing shadow rewrite"
        ));
    }
    let new_epoch = rt
        .manifest
        .writer_epoch
        .max(rt.manifest.timeline)
        .max(base_epoch)
        .saturating_add(1)
        .max(1);
    rt.manifest.writer_epoch = new_epoch;
    rt.manifest.timeline = new_epoch;
    rt.manifest.fork_seq = 0;
    rt.manifest.truncated = false;
    rt.manifest.row_bytes = row_bytes;
    if let Some(h) = rt.manifest.history.iter_mut().find(|h| h.t == new_epoch) {
        h.f = 0;
    } else {
        rt.manifest
            .history
            .push(crate::persist2::format::HistoryEntry { t: new_epoch, f: 0 });
        if rt.manifest.history.len() > crate::persist2::format::HISTORY_MAX {
            let d = rt.manifest.history.len() - crate::persist2::format::HISTORY_MAX;
            rt.manifest.history.drain(0..d);
        }
    }
    let mut shards: Vec<Vec<crate::persist2::format::ObjRec>> = vec![Vec::new(); 256];
    for r in recs {
        shards[r.key[0] as usize].push(r);
    }
    for list in shards.iter_mut() {
        list.sort_by_key(|a| a.key);
    }
    rt.manifest
        .shards
        .resize(256, crate::persist2::format::ShardRec::default());
    let mut new_hashes: Vec<u64> = vec![0; 256];
    for (shard, list) in shards.iter().enumerate() {
        if list.is_empty() {
            rt.manifest.shards[shard] = crate::persist2::format::ShardRec {
                e: new_epoch,
                s: seq,
                n: 0,
                l: 0,
                c: 0,
            };
            continue;
        }
        new_hashes[shard] = rec_shard_hash(list);
        rt.checkpoint_shard_deferred(shard as u8, list, seq, now_ms)
            .await?;
    }
    rt.manifest.wal_floor = rt.next_wal.max(1);
    rt.commit_manifest(now_ms).await?;
    state
        .v2_shard_hashes
        .lock()
        .unwrap()
        .insert(ns.to_string(), new_hashes);
    state
        .timeline
        .store(new_epoch, std::sync::atomic::Ordering::Relaxed);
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
        if state.cfg.parsed_features.state_format != "v1" {
            if let Err(e) = persist_v2_ns(state, &ns, now_ms).await {
                if state.cfg.parsed_features.state_format == "v2" {
                    errors.push(format!("v2 {ns}: {e}"));
                } else {
                    state.metrics.persist_inc("v2_shadow", "error");
                }
            }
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
        match persist_incremental_ns_locked(state, &ns, now_ms).await {
            Err(e) => errors.push(format!("wal/{ns}: {e}")),
            Ok(false) => {}
            Ok(true) if state.cfg.parsed_features.state_format != "v1" => {
                if let Err(e) = persist_v2_ns(state, &ns, now_ms).await {
                    if state.cfg.parsed_features.state_format == "v2" {
                        errors.push(format!("v2/{ns}: {e}"));
                    } else {
                        state.metrics.persist_inc("v2_shadow", "error");
                    }
                }
            }
            Ok(true) => {}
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
) -> Result<bool, String> {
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
        IncrementalPlan::Skip => Ok(false),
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
                Ok(true)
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
            if let Err(e) = conditional_wal_put(state, &store, &key, &compressed, &opts).await {
                state.metrics.persist_inc("v1_wal", "error");
                return Err(e);
            }
            if let Err(StoreError::NotWriter) = state.lease_state.check(0) {
                state.metrics.persist_inc("v1_wal", "unconfirmed");
                return Err("lease expired after WAL write".into());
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
            Ok(true)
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
        sign_window: None,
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
) -> Result<(bool, Option<PersistedWal>), String> {
    let ms = timeout_ms.max(1);
    match tokio::time::timeout(Duration::from_millis(ms), store.get(meta_bucket, key)).await {
        Ok(Ok(r)) if r.status == 404 => Ok((false, None)),
        Ok(Ok(r)) if r.status == 200 => Ok((true, decode_wal_bytes(&r.body, ns))),
        Ok(Ok(r)) => Err(format!("WAL get for ns {ns} status {} ({key})", r.status)),
        Ok(Err(e)) => Err(format!("WAL get for ns {ns} failed: {e}")),
        Err(_) => Err(format!("WAL get for ns {ns} timed out ({key})")),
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
) -> Result<WalReplayOutcome, String> {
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
                return Err(format!(
                    "WAL list for ns {ns} status {} (base state preserved)",
                    res.status
                ));
            }
            Err(e) => {
                return Err(format!("WAL list for ns {ns} failed: {e}"));
            }
        }
    }
    if keys.is_empty() {
        let (existed, wal) =
            load_wal_at(store, meta_bucket, &wal_key(bucket, ns), timeout, ns).await?;
        let mut replayed = false;
        if let Some(wal) = wal {
            match apply_wal_to_ns(ns_state, &wal, now_ms) {
                Ok(final_seq) => {
                    replayed = final_seq != base_seq;
                    if replayed {
                        ns_state.ensure_filter();
                    }
                }
                Err(e) => crate::logging::emit_auto(
                    "warn",
                    format!("kvs3-kvcat warning: ignoring WAL for ns {ns}: {e}"),
                ),
            }
        }
        if replayed {
            debug_verify_indexes(ns_state);
        }
        return Ok(WalReplayOutcome {
            wal_present: existed,
            replayed,
        });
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
            None => crate::logging::emit_auto(
                "warn",
                format!(
                    "kvs3-kvcat warning: ignoring malformed WAL segment key for ns {ns}: {key}"
                ),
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
            crate::logging::emit_auto(
                "warn",
                format!(
                "kvs3-kvcat warning: ignoring WAL segment for ns {ns} with foreign state_id: {}",
                seg.key
            ),
            );
            continue;
        }
        let (_existed, maybe_wal) =
            load_wal_at(store, meta_bucket, &seg.key, timeout_ms, ns).await?;
        let Some(wal) = maybe_wal else {
            crate::logging::emit_auto("error", format!(
                "kvs3-kvcat warning: WAL segment for ns {ns} missing/corrupt: {}; stopping WAL replay",
                seg.key
            ));
            break;
        };
        if wal.base_seq != seg.first_seq - 1
            || wal.deltas.first().map(|d| d.seq) != Some(seg.first_seq)
            || wal.deltas.last().map(|d| d.seq) != Some(seg.last_seq)
        {
            crate::logging::emit_auto("warn", format!(
                "kvs3-kvcat warning: WAL segment for ns {ns} does not match its key range: {}; stopping WAL replay",
                seg.key
            ));
            break;
        }
        if wal.base_state_id != 0 && wal.base_state_id != ns_state.state_id {
            crate::logging::emit_auto("warn", format!(
                "kvs3-kvcat warning: ignoring WAL segment for ns {ns} base_state_id {} != state state_id {}: {}",
                wal.base_state_id, ns_state.state_id, seg.key
            ));
            continue;
        }
        if wal.base_seq > ns_state.seq {
            crate::logging::emit_auto("warn", format!(
                "kvs3-kvcat warning: WAL segment for ns {ns} has a gap (base_seq {} > state seq {}): {}; stopping WAL replay",
                wal.base_seq, ns_state.seq, seg.key
            ));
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
                    crate::logging::emit_auto("warn", format!(
                        "kvs3-kvcat warning: ignoring overlapping WAL segment for ns {ns}: {e}; stopping WAL replay"
                    ));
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
                    crate::logging::emit_auto("warn", format!(
                        "kvs3-kvcat warning: ignoring WAL segment for ns {ns}: {e}; stopping WAL replay"
                    ));
                    break;
                }
            }
        }
    }
    if replayed {
        debug_verify_indexes(ns_state);
    }
    Ok(WalReplayOutcome {
        wal_present: true,
        replayed,
    })
}

pub async fn load_state_checked(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    bucket: &str,
    ns: &str,
) -> Result<Option<NsState>, String> {
    let primary = load_state_at(store, meta_bucket, &state_key(bucket, ns)).await;
    let mut ns_state = match primary {
        Some(s) => s,
        None => match load_state_at(store, meta_bucket, &legacy_state_key(ns)).await {
            Some(s) => s,
            None => return Ok(None),
        },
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
    .await?;
    Ok(Some(ns_state))
}

pub async fn load_state(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    bucket: &str,
    ns: &str,
) -> Option<NsState> {
    load_state_checked(store, meta_bucket, bucket, ns)
        .await
        .ok()
        .flatten()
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
                if let Some(ns) = rest.strip_suffix("/v2/MANIFEST") {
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
    // CP-11 §9: always inspect the legacy layout too; a namespace that only
    // exists in legacy layout is imported only if up to 8 of its Present
    // objects are owned by this data bucket (HEAD probe).
    let mut legacy_only: Vec<String> = Vec::new();
    {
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
                            legacy_only.push(ns.to_string());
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
    for ns in legacy_only {
        let st = load_state_at(store, meta_bucket, &legacy_state_key(&ns)).await;
        let mut owned = false;
        if let Some(st) = st {
            let candidates: Vec<String> = st.present_keys().into_iter().take(8).collect();
            for key in candidates {
                let Ok(kid) = kvs3_common::key::parse_key_id(&key) else {
                    continue;
                };
                let Ok(obj_key) = kvs3_common::key::object_key(&ns, &kid.block_hash, kid.group_idx)
                else {
                    continue;
                };
                if let Ok(Ok(head)) = tokio::time::timeout(
                    Duration::from_millis(timeout_ms.max(1)),
                    store.head(bucket, &obj_key),
                )
                .await
                {
                    if head.status == 200 {
                        owned = true;
                        break;
                    }
                }
            }
        }
        if owned {
            out.push(ns);
        } else {
            kvs3_common::obs::log_event(
                "legacy_ns_unowned",
                "warn",
                &kvs3_common::obs::LogCtx::default(),
                "legacy namespace has no objects in this bucket; skipping import",
                &[("ns", &ns)],
            );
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
/// AV-03 takeover: authoritatively reload each namespace (state-latest ETag +
/// WAL list), rotate `state_id`, and rewrite the base state under the new
/// conditional ETag. Caller has just acquired the lease.
pub async fn takeover_reauthoritative(state: &Arc<KvcatState>, now_ms: u64) -> Vec<String> {
    let _persist_guard = state.persist_lock.lock().await;
    let nss: Vec<String> = state.namespaces.read().unwrap().keys().cloned().collect();
    let mut errors = Vec::new();
    for ns in nss {
        let outcome = match load_ns_boot_once(state, &ns, now_ms, WAL_RETRY_BUDGET).await {
            Ok(o) => o,
            Err(BootLoadErr::Failed(e)) | Err(BootLoadErr::Transient(e)) => {
                errors.push(format!("takeover reload {ns}: {e}"));
                continue;
            }
        };
        let mut st = outcome.ns_state;
        state.configure_log(&mut st);
        st.state_id = crate::state::fresh_state_id();
        let seq = st.seq;
        let objects = st.present_count;
        {
            let mut map = state.namespaces.write().unwrap();
            map.insert(ns.clone(), st);
        }
        state.forget_namespace_runtime(&ns);
        state.update_ns_stats(&ns, objects, seq, 0, 0);
        if let Err(e) = persist_state_inner(state, &ns).await {
            errors.push(format!("takeover rewrite {ns}: {e}"));
        }
        if state.cfg.parsed_features.state_format != "v1" {
            if let Some(store) = state.store.clone() {
                let epoch = state
                    .lease_state
                    .epoch()
                    .max(state.timeline.load(std::sync::atomic::Ordering::Relaxed))
                    .max(1);
                let create_role = if state.cfg.parsed_features.state_format == "shadow" {
                    "shadow"
                } else {
                    "primary"
                };
                match crate::persist2::runtime::V2Runtime::open_with_role(
                    store,
                    &state.cfg.kvcat_meta_bucket,
                    &state.cfg.s3_bucket,
                    &ns,
                    epoch,
                    now_ms,
                    128,
                    create_role,
                )
                .await
                {
                    Ok(mut rt) => {
                        if !(state.cfg.parsed_features.state_format == "shadow"
                            && rt.manifest.role == "primary")
                        {
                            let holder = state.lease_state.holder();
                            if let Err(e) =
                                crate::persist2::fence::fence_ns(&mut rt, &holder, now_ms).await
                            {
                                errors.push(format!("takeover fence {ns}: {e}"));
                            }
                        }
                    }
                    Err(e) => errors.push(format!("takeover fence open {ns}: {e}")),
                }
            }
            if let Err(e) = persist_v2_ns(state, &ns, now_ms).await {
                errors.push(format!("takeover v2 rewrite {ns}: {e}"));
            }
        }
    }
    errors
}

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
            if state.cfg.parsed_features.state_format != "v1" {
                use crate::persist2::runtime::V2LoadError;
                match crate::persist2::runtime::recover_v2_typed(
                    store.clone(),
                    &state.cfg.kvcat_meta_bucket,
                    &state.cfg.s3_bucket,
                    &ns,
                    real_now_ms(),
                )
                .await
                {
                    Ok(loaded_v2) => {
                        let now_ms = real_now_ms();
                        let mut ns_state =
                            crate::persist2::runtime::loaded_to_ns_state(&loaded_v2, now_ms);
                        state.configure_log(&mut ns_state);
                        ns_state.ensure_filter();
                        if ns_state.last_active_ms == 0 {
                            ns_state.last_active_ms = now_ms;
                        }
                        let loaded_seq = ns_state.seq;
                        {
                            let mut map = state.namespaces.write().unwrap();
                            map.insert(ns.clone(), ns_state);
                            state
                                .metrics
                                .namespaces
                                .store(map.len() as u64, std::sync::atomic::Ordering::Relaxed);
                        }
                        state.mark_loaded_persisted(&ns, loaded_seq);
                        state.clear_ns_failed(&ns);
                        loaded += 1;
                        continue;
                    }
                    Err(V2LoadError::NoManifest) => {
                        state.clear_ns_failed(&ns);
                        continue;
                    }
                    Err(V2LoadError::Transient(e)) => {
                        let msg = format!("v2 load {ns}: {e}");
                        state.mark_ns_failed(&ns, &msg);
                        errors.push(msg);
                        continue;
                    }
                    Err(V2LoadError::Corrupt(e)) => {
                        let msg = format!("v2 load {ns}: {e}");
                        state.mark_ns_failed(&ns, &msg);
                        errors.push(msg);
                        continue;
                    }
                }
            }
            state.clear_ns_failed(&ns);
            continue;
        }
        if resp.status != 200 {
            let msg = format!("state get {ns} status {}", resp.status);
            state.mark_ns_failed(&ns, &msg);
            errors.push(msg);
            continue;
        }
        if let Some(etag) = resp.headers.get("etag") {
            state.mark_state_etag(&ns, etag);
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
        state.configure_log(&mut ns_state);
        ns_state.ensure_filter();
        ns_state.rebuild_indexes();
        if ns_state.last_active_ms == 0 {
            ns_state.last_active_ms = now_ms;
        }
        let base_seq = ns_state.seq;
        let outcome = match replay_wal_for_ns(
            &store,
            &state.cfg.kvcat_meta_bucket,
            &state.cfg.s3_bucket,
            &ns,
            &mut ns_state,
            state.cfg.s3_timeout_ms,
            now_ms,
        )
        .await
        {
            Ok(o) => o,
            Err(e) => {
                state.mark_ns_failed(&ns, &e);
                errors.push(e);
                continue;
            }
        };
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
#[derive(Debug)]
pub struct BootLoadOutcome {
    pub ns_state: NsState,
    pub truncated: Option<String>,
    pub wal_present: bool,
    pub wal_replayed: bool,
    /// Non-truncation read-only gate reason from MANIFEST life/restore state.
    pub readonly_reason: Option<String>,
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
        sign_window: None,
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
                    crate::logging::emit_auto(
                        "warn",
                        format!("kvs3-kvcat warning: boot ignoring WAL for ns {ns}: {e}"),
                    );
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
            None => crate::logging::emit_auto(
                "warn",
                format!(
                    "kvs3-kvcat warning: ignoring malformed WAL segment key for ns {ns}: {key}"
                ),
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
            crate::logging::emit_auto(
                "warn",
                format!(
                "kvs3-kvcat warning: ignoring WAL segment for ns {ns} with foreign state_id: {}",
                seg.key
            ),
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
            crate::logging::emit_auto(
                "error",
                format!(
                "kvs3-kvcat warning: ignoring WAL segment for ns {ns} base_state_id mismatch: {}",
                seg.key
            ),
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
                crate::logging::emit_auto(
                    "warn",
                    format!("kvs3-kvcat warning: boot WAL apply for ns {ns}: {e}"),
                );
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

/// Freeze v1 state for a namespace promoted to v2: copy state-latest.zst to
/// kvcat-meta/{bucket}/v1-frozen/{ns}/, HEAD/GET verify, then delete the
/// original v1 state and WAL via delete_checked.
pub async fn freeze_v1_state(state: &KvcatState, ns: &str) -> Result<bool, String> {
    let store = state
        .store
        .clone()
        .ok_or_else(|| "no object store".to_string())?;
    let meta = state.cfg.kvcat_meta_bucket.clone();
    let bucket = state.cfg.s3_bucket.clone();
    let src_key = state_key(&bucket, ns);
    let resp = store
        .get(&meta, &src_key)
        .await
        .map_err(|e| e.to_string())?;
    if resp.status == 404 {
        return Ok(false);
    }
    if resp.status != 200 {
        return Err(format!("freeze v1 {ns}: get status {}", resp.status));
    }
    let body = resp.body;
    let dst_key = format!("kvcat-meta/{bucket}/v1-frozen/{ns}/state-latest.zst");
    let opts = CallOpts {
        max_body: STATE_READ_MAX,
        timeout: Some(Duration::from_secs(30)),
        ..Default::default()
    };
    let put = store
        .put_opts(&meta, &dst_key, &body, &Default::default(), &opts)
        .await
        .map_err(|e| e.to_string())?;
    if put.status != 200 {
        return Err(format!("freeze v1 {ns}: copy put status {}", put.status));
    }
    let head = store
        .head(&meta, &dst_key)
        .await
        .map_err(|e| e.to_string())?;
    if head.status != 200 {
        return Err(format!(
            "freeze v1 {ns}: verify head status {}",
            head.status
        ));
    }
    match head
        .headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
    {
        Some(n) if n == body.len() => {}
        Some(n) => {
            return Err(format!(
                "freeze v1 {ns}: copied length {n} != {}",
                body.len()
            ))
        }
        None => {
            let back = store
                .get(&meta, &dst_key)
                .await
                .map_err(|e| e.to_string())?;
            if back.status != 200 || back.body != body {
                return Err(format!("freeze v1 {ns}: readback mismatch"));
            }
        }
    }
    let mut keys: Vec<DeletableKey> = Vec::new();
    for raw in [src_key.clone(), wal_key(&bucket, ns)] {
        if let Ok(dk) = deletable_meta_key(&bucket, ns, &raw) {
            keys.push(dk);
        }
    }
    let prefix = wal_prefix(&bucket, ns);
    let mut token: Option<String> = None;
    loop {
        let res = store
            .list(&meta, Some(&prefix), Some(1000), token.as_deref())
            .await
            .map_err(|e| e.to_string())?;
        if res.status != 200 {
            return Err(format!("freeze v1 {ns}: list WAL status {}", res.status));
        }
        for e in res.keys {
            if let Ok(dk) = deletable_meta_key(&bucket, ns, &e.key) {
                if !keys.iter().any(|k| k.as_str() == dk.as_str()) {
                    keys.push(dk);
                }
            }
        }
        match res.next_token {
            Some(t) => token = Some(t),
            None => break,
        }
    }
    if !keys.is_empty() {
        let outcomes = crate::deleter::delete_checked(state, &meta, &keys).await;
        let complete = outcomes.iter().all(|o| {
            matches!(
                o,
                crate::deleter::KeyOutcome::Deleted | crate::deleter::KeyOutcome::Missing
            )
        });
        if !complete {
            return Err(format!("freeze v1 {ns}: delete incomplete {outcomes:?}"));
        }
    }
    Ok(true)
}

/// CP-11 §8 shadow promotion check: compare v1 and v2 state; promote only when
/// seq and all 256 shard digests match, then freeze v1.
async fn try_promote_shadow(
    state: &Arc<KvcatState>,
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    ns: &str,
    loaded: crate::persist2::runtime::LoadedV2,
    now_ms: u64,
    wal_budget: Duration,
) -> Result<Option<crate::persist2::runtime::LoadedV2>, BootLoadErr> {
    let bucket = state.cfg.s3_bucket.clone();
    let key = state_key(&bucket, ns);
    let opts = CallOpts {
        max_body: STATE_READ_MAX,
        timeout: Some(Duration::from_secs(30)),
        sign_window: None,
    };
    let resp = state
        .s3_timeout(store.get_opts(meta_bucket, &key, &opts))
        .await
        .map_err(|e| BootLoadErr::Transient(format!("shadow v1 state get {ns}: {e}")))?;
    let mut v1 = if resp.status == 200 {
        decode_state_blocking(resp.body)
            .await
            .map_err(|e| BootLoadErr::Failed(format!("shadow v1 decode {ns}: {e}")))?
    } else if resp.status == 404 {
        NsState::default()
    } else if resp.status == 401 || resp.status == 403 || resp.status >= 500 {
        return Err(BootLoadErr::Transient(format!(
            "shadow v1 state get {ns} status {}",
            resp.status
        )));
    } else {
        return Err(BootLoadErr::Failed(format!(
            "shadow v1 state get {ns} status {}",
            resp.status
        )));
    };
    state.configure_log(&mut v1);
    v1.ensure_filter();
    v1.rebuild_indexes();
    if v1.last_active_ms == 0 {
        v1.last_active_ms = now_ms;
    }
    let (_wp, _wr, truncated) = replay_wal_boot(
        store,
        meta_bucket,
        &bucket,
        ns,
        &mut v1,
        state.cfg.s3_timeout_ms,
        now_ms,
        wal_budget,
    )
    .await;
    if truncated.is_some() {
        crate::logging::emit_auto(
            "error",
            format!("promote_refused ns={ns} reason=v1_truncated"),
        );
        return Ok(None);
    }
    let mut v1_recs: BTreeMap<[u8; 36], crate::persist2::format::ObjRec> = BTreeMap::new();
    for r in crate::persist2::runtime::ns_state_to_recs(&v1) {
        v1_recs.insert(r.key, r);
    }
    let d1 = crate::persist2::runtime::V2Runtime::snapshot_digests(&v1_recs);
    let d2 = crate::persist2::runtime::V2Runtime::snapshot_digests(&loaded.records);
    let mismatched = d1.iter().zip(d2.iter()).filter(|(a, b)| a != b).count();
    if v1.seq != loaded.last_seq || mismatched != 0 {
        kvs3_common::obs::log_event(
            "promote_refused",
            "warn",
            &kvs3_common::obs::LogCtx::default(),
            "shadow promotion refused: digests differ",
            &[("ns", ns), ("mismatched_shards", &mismatched.to_string())],
        );
        return Ok(None);
    }
    crate::persist2::runtime::set_manifest_role(
        store.clone(),
        meta_bucket,
        &bucket,
        ns,
        "primary",
        now_ms,
    )
    .await
    .map_err(|e| BootLoadErr::Failed(format!("shadow promote CAS {ns}: {e}")))?;
    freeze_v1_state(state, ns)
        .await
        .map_err(|e| BootLoadErr::Failed(format!("v1 freeze {ns}: {e}")))?;
    let mut promoted = loaded;
    promoted.manifest.role = "primary".to_string();
    Ok(Some(promoted))
}

fn finish_v2_outcome(
    state: &Arc<KvcatState>,
    loaded: crate::persist2::runtime::LoadedV2,
    now_ms: u64,
) -> BootLoadOutcome {
    let mut ns_state = crate::persist2::runtime::loaded_to_ns_state(&loaded, now_ms);
    let truncated = if loaded.damaged_wal {
        Some("wal_damaged".to_string())
    } else if loaded.manifest.truncated {
        Some("manifest_truncated".to_string())
    } else {
        ns_state.truncated.clone()
    };
    if let Some(reason) = &truncated {
        ns_state.truncated = Some(reason.clone());
        ns_state.state_id = crate::state::fresh_state_id();
    }
    // Seq rotation (CP-02/CP-11): old engines get one 410 and reload.
    let new_seq = ns_state
        .seq
        .saturating_add(1_000_000_000)
        .max(now_ms.saturating_mul(1000));
    ns_state.seq = new_seq;
    ns_state.reset_log(new_seq);
    ns_state.snapshot = None;
    ns_state.filter = None;
    state.seed_timeline_history(loaded.manifest.timeline, &loaded.manifest.history_pairs());
    let readonly_reason = if loaded.manifest.life != "active" {
        Some(format!("life_{}", loaded.manifest.life))
    } else {
        None
    };
    BootLoadOutcome {
        ns_state,
        truncated,
        wal_present: false,
        wal_replayed: false,
        readonly_reason,
    }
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
        sign_window: None,
    };
    let state_format = state.cfg.parsed_features.state_format.clone();
    if state_format == "v2" {
        use crate::persist2::runtime::V2LoadError;
        match crate::persist2::runtime::recover_v2_typed(
            store.clone(),
            meta_bucket,
            &state.cfg.s3_bucket,
            ns,
            now_ms,
        )
        .await
        {
            Ok(loaded) => {
                if loaded.manifest.role == "shadow" {
                    match try_promote_shadow(
                        state,
                        &store,
                        meta_bucket,
                        ns,
                        loaded,
                        now_ms,
                        wal_budget,
                    )
                    .await?
                    {
                        Some(promoted) => {
                            return Ok(finish_v2_outcome(state, promoted, now_ms));
                        }
                        None => {
                            // Stay in shadow mode: serve the authoritative v1
                            // state through the normal v1 path below.
                        }
                    }
                } else if loaded.manifest.role == "primary" {
                    // Resume a crashed freeze before opening writes (CP-11 §8).
                    freeze_v1_state(state, ns)
                        .await
                        .map_err(|e| BootLoadErr::Failed(format!("v2 freeze resume {ns}: {e}")))?;
                    if state.lease_state.mode() == crate::lease::LeaseMode::Enforce {
                        let le = state.lease_state.epoch();
                        if le > 0 && loaded.manifest.writer_epoch > le {
                            return Err(BootLoadErr::Failed(format!(
                                "fenced: MANIFEST writer_epoch {} is newer than lease epoch {le} for ns {ns}",
                                loaded.manifest.writer_epoch
                            )));
                        }
                    }
                    return Ok(finish_v2_outcome(state, loaded, now_ms));
                } else {
                    return Err(BootLoadErr::Failed(format!(
                        "v2 load {ns}: unsupported MANIFEST role {}",
                        loaded.manifest.role
                    )));
                }
            }
            Err(V2LoadError::NoManifest) => {
                // v2 namespace with no v2 MANIFEST may still have v1 state:
                // load it (shadow mode) via the v1 path below.
            }
            Err(V2LoadError::Transient(e)) => {
                return Err(BootLoadErr::Transient(format!("v2 load {ns}: {e}")));
            }
            Err(V2LoadError::Corrupt(e)) => {
                return Err(BootLoadErr::Failed(format!("v2 load {ns}: {e}")));
            }
        }
    } else {
        // CP-11 §8: state_format v1/shadow must not serve when the MANIFEST is
        // primary (would overwrite newer v2 state with stale v1).
        use crate::persist2::runtime::V2LoadError;
        match crate::persist2::runtime::boot_manifest(&store, meta_bucket, &state.cfg.s3_bucket, ns)
            .await
        {
            Ok(Some(m)) if m.role == "primary" => {
                return Err(BootLoadErr::Failed(format!(
                    "ns {ns}: v2 MANIFEST role=primary while state_format={state_format}; run kvcat export-v1 --ns {ns} first"
                )));
            }
            Ok(_) => {}
            Err(V2LoadError::Transient(e)) => {
                return Err(BootLoadErr::Transient(format!("MANIFEST check {ns}: {e}")));
            }
            Err(V2LoadError::Corrupt(e)) => {
                return Err(BootLoadErr::Failed(format!("MANIFEST corrupt {ns}: {e}")));
            }
            Err(V2LoadError::NoManifest) => {}
        }
    }
    let primary_key = state_key(&state.cfg.s3_bucket, ns);
    let primary = match state
        .s3_timeout(store.get_opts(meta_bucket, &primary_key, &opts))
        .await
    {
        Ok(r) => r,
        Err(e) => return Err(BootLoadErr::Transient(format!("state get {ns}: {e}"))),
    };
    let mut loaded_etag: Option<String> = None;
    if primary.status == 200 {
        loaded_etag = primary.headers.get("etag").cloned();
    }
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
            if legacy.status == 200 {
                loaded_etag = legacy.headers.get("etag").cloned();
            }
            Some(legacy)
        }
    } else {
        Some(primary)
    };
    if let Some(etag) = &loaded_etag {
        state.mark_state_etag(ns, etag);
    }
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
    state.configure_log(&mut ns_state);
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
        crate::logging::emit_auto(
            "warn",
            format!(
                "ns_truncated{{ns={ns},reason={reason},last_seq={}}}",
                ns_state.seq
            ),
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
        readonly_reason: None,
    })
}

/// Fuzz-only entry points for raw JSON state/WAL parsing (no zstd, so the
/// fuzzer time goes into the state machine rather than the codec).
#[cfg(fuzzing)]
pub mod fuzz_api {
    use super::*;

    pub fn decode_wal_json(raw: &[u8]) -> Option<PersistedWal> {
        serde_json::from_slice(raw).ok()
    }

    pub fn decode_state_json(raw: &[u8]) -> Result<NsState, String> {
        crate::state::fuzz_api::decode_state_json(raw)
    }

    pub fn apply_wal_json(state: &mut NsState, raw: &[u8], now_ms: u64) -> Result<u64, String> {
        let wal: PersistedWal = serde_json::from_slice(raw).map_err(|e| format!("json: {e}"))?;
        apply_wal_to_ns(state, &wal, now_ms)
    }

    pub fn apply_wal(state: &mut NsState, wal: &PersistedWal, now_ms: u64) -> Result<u64, String> {
        apply_wal_to_ns(state, wal, now_ms)
    }
}

#[cfg(test)]
#[path = "tests/snapshot.rs"]
mod tests;
