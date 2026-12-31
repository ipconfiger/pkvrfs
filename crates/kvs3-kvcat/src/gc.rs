use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use kvs3_common::key::{
    deletable_meta_key, deletable_row_key, deletable_seg_key, object_key, parse_key_id,
    DeletableKey,
};
use kvs3_common::s3::ObjectStore;
use kvs3_common::xxh3::xxh3_hex;

use crate::deleter::{delete_checked, KeyOutcome};
use crate::dwpd;
use crate::snapshot::{snap_key, state_key};
use crate::state::{Durability, KvcatState, ObjState, PendingVerify, TrashEntry};

const N_RELOAD: f64 = 516_000.0;

/// Interim v1 GC TTL cap derived from average row size (CS-02).
pub fn interim_ttl_cap(row_bytes: u64, w_avg_bytes_per_s: f64, grace_s: u64) -> u64 {
    if row_bytes == 0 || w_avg_bytes_per_s <= 0.0 {
        return 3600;
    }
    let rows_per_s = w_avg_bytes_per_s / row_bytes as f64;
    if rows_per_s <= 0.0 {
        return 3600;
    }
    let raw = (0.5 * N_RELOAD / rows_per_s).floor() as i64 - grace_s as i64;
    raw.clamp(60, 3600) as u64
}

fn object_key_for_kid(ns: &str, kid: &str) -> Option<String> {
    let ok = parse_key_id(kid).ok()?;
    object_key(ns, &ok.block_hash, ok.group_idx).ok()
}

struct DeleteTarget {
    obj_key: DeletableKey,
    /// (group index, key index, captured incarnation generation)
    chunks: Vec<(usize, usize, u32)>,
}

async fn persist_delete_intents(
    state: &KvcatState,
    ns: &str,
    items: &[(String, u32)],
    now_ms: u64,
) -> Result<(), String> {
    if items.is_empty() {
        return Ok(());
    }
    let store = state
        .store
        .clone()
        .ok_or_else(|| "no object store".to_string())?;
    let sf = state.cfg.parsed_features.state_format.as_str();
    if sf == "v2" || sf == "shadow" {
        use crate::persist2::codec;
        use crate::persist2::wal::{WalRecord, REC_DEL_INTENT};
        let epoch = state
            .lease_state
            .epoch()
            .max(state.timeline.load(std::sync::atomic::Ordering::Relaxed))
            .max(1);
        let mut rt = crate::persist2::runtime::V2Runtime::open(
            store.clone(),
            &state.cfg.kvcat_meta_bucket,
            &state.cfg.s3_bucket,
            ns,
            epoch,
            now_ms,
            128,
        )
        .await?;
        let seq = state
            .namespaces
            .read()
            .unwrap()
            .get(ns)
            .map(|s| s.seq)
            .unwrap_or(0);
        let mut pitems: Vec<([u8; 36], u32)> = Vec::with_capacity(items.len());
        for (k, g) in items {
            let kid = crate::persist2::runtime::key_string_to_id(k)
                .ok_or_else(|| format!("bad key for delete intent: {k}"))?;
            pitems.push((kid, *g));
        }
        // 1000 key cap per DEL_INTENT payload.
        for chunk in pitems.chunks(1000) {
            let payload = codec::payload_del_intent(seq, chunk)?;
            let rec = WalRecord {
                kind: REC_DEL_INTENT,
                flags: 0,
                seq,
                at_ms: now_ms,
                payload,
            };
            rt.append_wal(&[rec], now_ms).await?;
        }
    }
    if sf == "v1" || sf == "shadow" {
        crate::snapshot::persist_state_intent(state, ns).await?;
    }
    Ok(())
}

struct DeleteBatch {
    bucket: String,
    targets: Vec<DeleteTarget>,
}

#[derive(Debug, Clone, Default)]
pub struct GcReport {
    pub usage: f64,
    pub accounted_ratio: f64,
    pub cross_check_warning: bool,
    pub tombstoned: u64,
    pub purged: u64,
    pub delete_batches: u64,
    pub delete_errors: u64,
    pub grace_violations: u64,
    pub trash_pending_phys: f64,
    pub reclaimed_namespaces: u64,
    pub due_backlog: u64,
    pub poisoned: u64,
}

pub async fn current_usage(state: &KvcatState) -> f64 {
    if let Some(v) = *state.mock_usage_override.lock().unwrap() {
        return v;
    }
    dwpd::read_usage(&state.cfg).await.unwrap_or(0.0)
}

/// Effective capacity for GC/DWPD: min(statvfs measured, configured
/// total_bytes), falling back to configured/default capacity when unavailable.
pub async fn effective_capacity_bytes(state: &KvcatState) -> u64 {
    let measured = dwpd::statvfs_total(&state.cfg);
    match (state.cfg.total_bytes, measured) {
        (Some(c), Some(m)) if m > 0 => c.min(m),
        (Some(c), _) => c,
        (None, Some(m)) if m > 0 => m,
        _ => state.cfg.total_capacity_bytes(),
    }
}

async fn effective_total(state: &KvcatState, usage_is_mock: bool) -> u64 {
    if usage_is_mock {
        if let Some(c) = state.cfg.total_bytes {
            return c;
        }
    }
    effective_capacity_bytes(state).await
}

fn update_trash_pending(state: &KvcatState, usage: f64, total: u64, now_ms: u64) -> f64 {
    let grace_ms = state.cfg.trash_grace_s.saturating_mul(1000);
    let mut q = state.trash_pending.lock().unwrap();
    while let Some(front) = q.front() {
        if now_ms.saturating_sub(front.purge_at_ms) >= grace_ms {
            q.pop_front();
        } else {
            break;
        }
    }
    let mut prev = state.last_usage.lock().unwrap();
    if let Some(prev_usage) = *prev {
        if usage + 1e-12 < prev_usage {
            let mut dropped = (prev_usage - usage) * total as f64;
            while dropped > 0.0 {
                let Some(mut front) = q.pop_front() else {
                    break;
                };
                if front.phys_bytes <= dropped {
                    dropped -= front.phys_bytes;
                } else {
                    front.phys_bytes -= dropped;
                    dropped = 0.0;
                    q.push_front(front);
                }
            }
        }
    }
    *prev = Some(usage);
    q.iter().map(|e| e.phys_bytes).sum()
}

fn push_trash_pending(state: &KvcatState, at_ms: u64, phys_bytes: f64) {
    if phys_bytes <= 0.0 {
        return;
    }
    state.trash_pending.lock().unwrap().push_back(TrashEntry {
        purge_at_ms: at_ms,
        phys_bytes,
    });
}

async fn verify_one(
    store: Arc<dyn ObjectStore>,
    bucket: String,
    obj_key: String,
    item: PendingVerify,
    expected: Option<(u32, String)>,
    timeout_ms: u64,
) -> Option<bool> {
    use crate::verify::{verify_kind, VerifyKind};
    let ms = timeout_ms.max(1);
    let kind = verify_kind(&item.reason);
    match kind {
        VerifyKind::Never => {
            // mac/unknown reasons never confirm corruption (CS-03 §1).
            return Some(false);
        }
        VerifyKind::Body => {
            let Some((exp_len, exp_xx)) = expected else {
                return Some(false);
            };
            let g =
                tokio::time::timeout(Duration::from_millis(ms), store.get(&bucket, &obj_key)).await;
            return match g {
                Ok(Ok(resp)) if resp.status == 200 => {
                    let len_bad = resp.body.len() as u32 != exp_len;
                    let xx_bad = !exp_xx.is_empty() && xxh3_hex(&resp.body) != exp_xx;
                    Some(len_bad || xx_bad)
                }
                Ok(Ok(resp)) if resp.status == 404 => Some(true),
                _ => None,
            };
        }
        VerifyKind::Head => {}
    }
    let head = tokio::time::timeout(Duration::from_millis(ms), store.head(&bucket, &obj_key)).await;
    let h = match head {
        Ok(Ok(h)) => h,
        _ => return None,
    };
    if h.status == 404 {
        // Any HEAD 404 confirmation requires the bucket to be listable
        // (max-keys=1): a missing/unauthorized bucket must never tombstone
        // objects (CS-03 T4).
        let listed = tokio::time::timeout(
            Duration::from_millis(ms),
            store.list(&bucket, None, Some(1), None),
        )
        .await;
        return match listed {
            Ok(Ok(r)) if r.status == 200 => Some(true),
            _ => None,
        };
    }
    if h.status != 200 {
        return None;
    }
    if !item.corrupt {
        // An object exists under the key: never delete it based on an absent report.
        return Some(false);
    }
    let Some((exp_len, exp_xx)) = expected else {
        return Some(false);
    };
    let hdr_len = h
        .headers
        .get("content-length")
        .and_then(|v| v.parse::<u32>().ok());
    let hdr_xx = h.headers.get("x-amz-meta-kv-xxh3").map(|s| s.as_str());
    match item.reason.as_str() {
        "len" | "ns" | "key" => {
            if item.reason == "len" {
                Some(hdr_len != Some(exp_len))
            } else {
                let want = if item.reason == "ns" {
                    Some(item.ns.as_str())
                } else {
                    Some(item.key.as_str())
                };
                let got = h
                    .headers
                    .get(if item.reason == "ns" {
                        "x-amz-meta-kv-ns"
                    } else {
                        "x-amz-meta-kv-key"
                    })
                    .map(|s| s.as_str());
                Some(got != want)
            }
        }
        _ => {
            let len_match = hdr_len == Some(exp_len);
            let xx_match = hdr_xx
                .map(|s| exp_xx.is_empty() || s.eq_ignore_ascii_case(&exp_xx))
                .unwrap_or(false);
            Some(!(len_match && xx_match))
        }
    }
}

/// Verify kvcat absent/corrupt reports before tombstoning.
/// Runs as an independent background task, with bounded concurrency and its
/// own timeout; never called from gc_tick.
/// Returns (confirmed, rejected).
pub async fn verify_pending_tombstones(state: &KvcatState, now_ms: u64) -> (u64, u64) {
    let Some(store) = state.store.clone() else {
        return (0, 0);
    };
    if !state.cfg.verify_enabled {
        return (0, 0);
    }
    const BATCH: usize = 64;
    let batch: Vec<PendingVerify> = {
        let mut q = state.pending_verify.lock().unwrap();
        let keys: Vec<(String, String)> = q.keys().take(BATCH).cloned().collect();
        keys.into_iter().filter_map(|k| q.remove(&k)).collect()
    };
    if batch.is_empty() {
        return (0, 0);
    }
    let timeout_ms = if state.cfg.verify_timeout_ms > 0 {
        state.cfg.verify_timeout_ms
    } else {
        state.cfg.s3_timeout_ms
    };
    let concurrency = state.cfg.verify_concurrency.max(1);
    let mut join = tokio::task::JoinSet::new();
    let mut next_idx = 0usize;
    let mut results: Vec<Option<Option<bool>>> = vec![None; batch.len()];
    while next_idx < batch.len() || !join.is_empty() {
        while next_idx < batch.len() && join.len() < concurrency {
            let item = batch[next_idx].clone();
            let obj_key = object_key_for_kid(&item.ns, &item.key);
            let (expected, bucket) = {
                let map = state.namespaces.read().unwrap();
                let obj = map.get(&item.ns).and_then(|st| st.objs.get(&item.key));
                match obj {
                    Some(o) => (
                        Some((o.len, o.xxh3.clone())),
                        o.durability.bucket(&state.cfg).to_string(),
                    ),
                    None => (None, state.cfg.s3_bucket.clone()),
                }
            };
            let store2 = store.clone();
            let bucket2 = bucket.clone();
            let idx = next_idx;
            join.spawn(async move {
                let outcome = match obj_key {
                    Some(k) => verify_one(store2, bucket2, k, item, expected, timeout_ms).await,
                    None => Some(false),
                };
                (idx, outcome)
            });
            next_idx += 1;
        }
        if let Some(Ok((idx, outcome))) = join.join_next().await {
            results[idx] = Some(outcome);
        }
    }
    let mut confirmed = 0u64;
    let mut rejected = 0u64;
    for (idx, item) in batch.into_iter().enumerate() {
        let outcome = results[idx].flatten();
        match outcome {
            Some(true) => {
                let why = if item.reason == "404" || !item.corrupt {
                    "absent"
                } else {
                    "corrupt"
                };
                let mut map = state.namespaces.write().unwrap();
                let mut applied = false;
                if let Some(st) = map.get_mut(&item.ns) {
                    if let Some(o) = st.objs.get(&item.key) {
                        // CS-03 §3: generation recheck; stale verdicts are dropped.
                        if o.gen == item.gen {
                            if matches!(o.state, ObjState::Present) {
                                applied = st.tombstone_reason(&item.key, now_ms, why);
                            } else if matches!(o.state, ObjState::Tomb { .. }) {
                                if let Some(o) = st.objs.get_mut(&item.key) {
                                    o.tomb_reason = why.to_string();
                                }
                                applied = true;
                            }
                        }
                    }
                }
                drop(map);
                if applied {
                    state.mark_dirty(&item.ns, now_ms);
                    state
                        .metrics
                        .verify_confirmed_total
                        .fetch_add(1, Ordering::Relaxed);
                    confirmed += 1;
                }
                if !item.instance.is_empty() {
                    let newly = state.note_reporter_verdict(&item.instance, false, now_ms);
                    if newly {
                        crate::logging::emit_auto(
                            "error",
                            format!("reporter_isolated{{instance={},rejected=0}}", item.instance),
                        );
                    }
                }
            }
            Some(false) => {
                state
                    .metrics
                    .verify_rejected_total
                    .fetch_add(1, Ordering::Relaxed);
                rejected += 1;
                if !item.instance.is_empty() {
                    let newly = state.note_reporter_verdict(&item.instance, true, now_ms);
                    if newly {
                        crate::logging::emit_auto(
                            "error",
                            format!("reporter_isolated{{instance={},rejected=1}}", item.instance),
                        );
                    }
                }
            }
            None => {
                let attempts = item.attempts.saturating_add(1);
                if attempts <= state.cfg.verify_max_attempts {
                    let mut q = state.pending_verify.lock().unwrap();
                    let id = (item.ns.clone(), item.key.clone());
                    if q.len() < state.cfg.verify_max_queue || q.contains_key(&id) {
                        let mut next = item.clone();
                        next.attempts = attempts;
                        q.entry(id).or_insert(next);
                    } else {
                        state
                            .metrics
                            .verify_queue_dropped_total
                            .fetch_add(1, Ordering::Relaxed);
                    }
                } else {
                    state
                        .metrics
                        .verify_errors_total
                        .fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
    if confirmed > 0 {
        state.snapshot_notify.notify_waiters();
    }
    (confirmed, rejected)
}

async fn reclaim_namespaces(state: &KvcatState, now_ms: u64) -> u64 {
    let idle_ms = state.cfg.ns_reclaim_idle_s.saturating_mul(1000);
    let active_ns: HashSet<String> = {
        let insts = state.instances.read().unwrap();
        insts
            .iter()
            .filter(|(_, i)| now_ms.saturating_sub(i.last_heartbeat_ms) <= 300_000)
            .map(|(_, i)| i.ns.clone())
            .collect()
    };
    let pending_ns: HashSet<String> = {
        let q = state.pending_verify.lock().unwrap();
        q.values().map(|p| p.ns.clone()).collect()
    };
    let candidates: Vec<String> = {
        let map = state.namespaces.read().unwrap();
        map.iter()
            .filter(|(ns, st)| {
                st.objs.is_empty()
                    && st.claim_table.is_empty()
                    && st.claims.is_empty()
                    && st.truncated.is_none()
                    && st.last_active_ms > 0
                    && now_ms.saturating_sub(st.last_active_ms) >= idle_ms
                    && !active_ns.contains(*ns)
                    && !pending_ns.contains(*ns)
            })
            .map(|(ns, _)| ns.clone())
            .collect()
    };
    if candidates.is_empty() {
        return 0;
    }
    let store = state.store.clone();
    let mut reclaimed = 0u64;
    for ns in candidates {
        if let Some(store) = &store {
            let bucket = state.cfg.kvcat_meta_bucket.clone();
            let mut keys = Vec::new();
            let mut assertion_ok = true;
            for raw in [
                snap_key(&state.cfg.s3_bucket, &ns),
                state_key(&state.cfg.s3_bucket, &ns),
            ] {
                match deletable_meta_key(&state.cfg.s3_bucket, &ns, &raw) {
                    Ok(k) => keys.push(k),
                    Err(_) => {
                        assertion_ok = false;
                        state
                            .metrics
                            .delete_key_rejected_total
                            .fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            if !assertion_ok {
                continue;
            }
            let outcomes = delete_checked(state, &bucket, &keys).await;
            let all_gone = outcomes
                .iter()
                .all(|o| matches!(o, KeyOutcome::Deleted | KeyOutcome::Missing));
            if !all_gone {
                crate::logging::emit_auto(
                    "warn",
                    format!(
                        "kvs3-kvcat warning: reclaim ns {ns} meta delete incomplete: {:?}",
                        outcomes
                    ),
                );
                continue;
            }
            let _ = store;
        }
        let removed = {
            let mut map = state.namespaces.write().unwrap();
            let removed = map.remove(&ns).is_some();
            state
                .metrics
                .namespaces
                .store(map.len() as u64, Ordering::Relaxed);
            removed
        };
        if removed {
            state.forget_namespace_runtime(&ns);
            reclaimed += 1;
            state
                .metrics
                .namespaces_reclaimed_total
                .fetch_add(1, Ordering::Relaxed);
        }
    }
    reclaimed
}

/// One GC round: usage update, hysteresis latch, indexed leaf LRU eviction,
/// single-delta tombstones, trash lag accounting, due purges, ns reclamation.
pub async fn gc_tick(state: &KvcatState, now_ms: u64) -> GcReport {
    let usage_mock =
        state.mock_usage_override.lock().unwrap().is_some() || state.cfg.usage_source == "mock";
    let grace_ms = state.cfg.grace_s.saturating_mul(1000);
    let temp_grace_ms = state.cfg.temp_grace_s.saturating_mul(1000);
    let ec = state.cfg.ec_factor();
    let total = if state.cfg.usage_source == "accounted" && !usage_mock {
        state
            .cfg
            .bucket_quota_bytes
            .or(state.cfg.total_bytes)
            .unwrap_or_else(|| state.cfg.total_capacity_bytes())
    } else {
        effective_total(state, usage_mock).await
    };
    let (present_count, tomb_count, present_bytes, tomb_bytes) = {
        let map = state.namespaces.read().unwrap();
        let mut pc = 0u64;
        let mut tc = 0u64;
        let mut pb = 0u64;
        let mut tb = 0u64;
        for st in map.values() {
            pc += st.present_count;
            tc += st.tomb_count;
            pb = pb.saturating_add(st.present_bytes);
            tb = tb.saturating_add(st.tomb_bytes);
        }
        (pc, tc, pb, tb)
    };
    let usage = if state.cfg.usage_source == "accounted" && !usage_mock {
        if total > 0 {
            (present_bytes.saturating_add(tomb_bytes)) as f64 * ec / total as f64
        } else {
            0.0
        }
    } else {
        current_usage(state).await
    };
    *state.metrics.usage_ratio.lock().unwrap() = usage;

    let mut report = GcReport {
        usage,
        ..Default::default()
    };

    let trash_pending_phys = update_trash_pending(state, usage, total, now_ms);
    report.trash_pending_phys = trash_pending_phys;
    let tomb_phys = tomb_bytes as f64 * ec;
    report.accounted_ratio = if total > 0 {
        present_bytes as f64 * ec / total as f64
    } else {
        0.0
    };
    if (usage - report.accounted_ratio).abs() > 0.05 {
        report.cross_check_warning = true;
        crate::logging::emit_auto(
            "warn",
            format!(
                "kvs3-kvcat warning: usage {usage:.3} differs from accounted {:+.3} by >5%",
                report.accounted_ratio
            ),
        );
    }
    state
        .metrics
        .objects
        .store(present_count, Ordering::Relaxed);
    state
        .metrics
        .tombstones
        .store(tomb_count, Ordering::Relaxed);

    {
        let mut map = state.namespaces.write().unwrap();
        for st in map.values_mut() {
            if usage >= state.cfg.ew {
                st.write_enabled = false;
            } else if usage < state.cfg.hw {
                st.write_enabled = true;
            }
        }
    }

    let mut evicting = state.gc_evicting.load(Ordering::Relaxed);
    if usage <= state.cfg.lw {
        evicting = false;
    }
    if usage > state.cfg.hw {
        evicting = true;
    }
    let target_phys = if evicting {
        ((usage - state.cfg.lw).max(0.0) * total as f64).max(0.0)
    } else {
        0.0
    };
    let need = (target_phys - tomb_phys - trash_pending_phys).max(0.0);
    let max_tombs = state.cfg.gc_max_tombstones_per_tick.max(1);
    let mut freed = 0.0f64;
    let mut tombstoned = 0u64;
    let mut delta_ns: Vec<String> = Vec::new();
    // Temp durability TTL expiry: tombstone expired Present Temp objects from
    // the per-namespace temp_index (bounded per tick, no full objs scan).
    let temp_ttl_ms = state.cfg.temp_ttl_s.saturating_mul(1000);
    if temp_ttl_ms > 0 {
        let mut remaining = max_tombs;
        let mut map = state.namespaces.write().unwrap();
        for (ns, st) in map.iter_mut() {
            if st.truncated.is_some() {
                continue;
            }
            let row_bytes = st.present_bytes.checked_div(st.present_count).unwrap_or(0);
            let cap = interim_ttl_cap(
                row_bytes,
                state.cfg.w_avg_for_capacity(total),
                state.cfg.temp_grace_s,
            );
            let eff_ttl_s = state.cfg.temp_ttl_s.min(cap);
            if eff_ttl_s < state.cfg.temp_ttl_s {
                let mut warn = state.ttl_warn_last.lock().unwrap();
                let last = warn.get(ns).copied().unwrap_or(0);
                if last == 0 || now_ms.saturating_sub(last) >= 3_600_000 {
                    warn.insert(ns.clone(), now_ms);
                    drop(warn);
                    crate::logging::emit_auto("warn", format!(
                        "kvs3-kvcat warning: TTL_DELETE_RATE ns={ns} configured_ttl_s={} effective_ttl_s={eff_ttl_s} row_bytes={row_bytes}",
                        state.cfg.temp_ttl_s
                    ));
                }
            }
            let cutoff = now_ms.saturating_sub(eff_ttl_s.saturating_mul(1000));
            let mut removes: Vec<String> = Vec::new();
            while remaining > 0 {
                let Some((t_store, key)) = st.temp_index.first().cloned() else {
                    break;
                };
                if t_store > cutoff {
                    break;
                }
                match st.apply_tombstone_reason(&key, now_ms, "ttl") {
                    Some(len) => {
                        freed += len as f64 * ec;
                        tombstoned += 1;
                        remaining -= 1;
                        removes.push(key);
                    }
                    None => {
                        st.temp_index.remove(&(t_store, key));
                    }
                }
            }
            // Emit the tombstone delta under the same namespaces write lock
            // as the state change so a concurrent publish can never interleave
            // an add between the tombstone and its remove delta (C083).
            if !removes.is_empty() {
                st.append_delta(vec![], removes);
                delta_ns.push(ns.clone());
            }
            if remaining == 0 {
                break;
            }
        }
    }
    let mut evict_tombstoned = 0u64;
    if evicting && need > 0.0 {
        let mut exhausted = false;
        {
            let mut map = state.namespaces.write().unwrap();
            let mut lru_removes: HashMap<String, Vec<String>> = HashMap::new();
            while freed + 1e-9 < need && evict_tombstoned < max_tombs as u64 {
                let mut best: Option<(String, (u8, u64, String))> = None;
                for (ns, st) in map.iter() {
                    if st.truncated.is_some() {
                        continue;
                    }
                    if let Some(t) = st.leaf_index.iter().next() {
                        let better = match &best {
                            None => true,
                            Some((bns, bt)) => {
                                (t.0, t.1, t.2.as_str(), ns.as_str())
                                    < (bt.0, bt.1, bt.2.as_str(), bns.as_str())
                            }
                        };
                        if better {
                            best = Some((ns.clone(), t.clone()));
                        }
                    }
                }
                let Some((ns, (_order, _ta, key))) = best else {
                    exhausted = true;
                    break;
                };
                let len = match map.get_mut(&ns) {
                    Some(st) => st.apply_tombstone_reason(&key, now_ms, "lru"),
                    None => None,
                };
                match len {
                    Some(len) => {
                        freed += len as f64 * ec;
                        tombstoned += 1;
                        evict_tombstoned += 1;
                        lru_removes.entry(ns).or_default().push(key);
                    }
                    None => {
                        if let Some(st) = map.get_mut(&ns) {
                            st.leaf_index.remove(&(_order, _ta, key));
                        }
                    }
                }
            }
            // Emit LRU tombstone deltas in the same write-lock scope (C083).
            for (ns, removes) in lru_removes {
                if let Some(st) = map.get_mut(&ns) {
                    st.append_delta(vec![], removes);
                    delta_ns.push(ns);
                }
            }
        }
        if exhausted && evict_tombstoned < max_tombs as u64 {
            evicting = false;
        }
    }
    delta_ns.sort();
    delta_ns.dedup();
    for ns in delta_ns {
        state.mark_dirty(&ns, now_ms);
    }
    report.tombstoned = tombstoned;
    if tombstoned > 0 {
        state.snapshot_notify.notify_waiters();
    }
    let keep_evicting = evicting && usage > state.cfg.lw;
    state.gc_evicting.store(keep_evicting, Ordering::Relaxed);

    {
        let mut map = state.namespaces.write().unwrap();
        for st in map.values_mut() {
            st.claims.retain(|_, c| c.exp_ms > now_ms);
            st.claim_table.expire(now_ms);
            // child_count entries are removed by parent_dec when they reach 0,
            // so no O(children) retain scan is needed here.
        }
    }

    // CP-12/C081 guards: audit mode and takeover quarantine suppress all GC
    // data deletions (zero S3 DELETE calls). Due tombstones stay indexed.
    let delete_phase_ok =
        state.cfg.parsed_features.delete_mode != "audit" && state.deletes_allowed(now_ms);
    // Collect at most gc_max_purges_per_tick due tombstones, grouped by ns so
    // each item does not clone its namespace name.
    let max_purges = if delete_phase_ok {
        state.cfg.gc_max_purges_per_tick.max(1)
    } else {
        0
    };
    let mut due_groups: Vec<(String, Vec<String>)> = Vec::new();
    let threshold = now_ms.saturating_sub(grace_ms);
    let temp_threshold = now_ms.saturating_sub(temp_grace_ms);
    {
        // Due backlog gauge across all namespaces (normal due tombstones plus
        // retry-due entries whose backoff elapsed).
        let map = state.namespaces.read().unwrap();
        let mut backlog = 0u64;
        let mut parked = 0u64;
        for st in map.values() {
            for r in st.gc_retry.values() {
                if r.failures > 0
                    && r.first_at_ms > 0
                    && now_ms.saturating_sub(r.first_at_ms) >= crate::delete::PARK_AFTER_MS
                {
                    parked += 1;
                }
            }
            if st.truncated.is_some() {
                continue;
            }
            for (at_ms, _) in st.durable_due_index.iter() {
                if *at_ms > threshold {
                    break;
                }
                backlog += 1;
            }
            for (at_ms, _) in st.temp_due_index.iter() {
                if *at_ms > temp_threshold {
                    break;
                }
                backlog += 1;
            }
            for (at_ms, key) in st.gc_retry_due.iter() {
                if *at_ms > now_ms {
                    break;
                }
                let dur = st
                    .objs
                    .get(key)
                    .map(|o| o.durability)
                    .unwrap_or(Durability::Durable);
                let thr = if dur == Durability::Temp {
                    temp_threshold
                } else {
                    threshold
                };
                if *at_ms > thr {
                    backlog += 1;
                }
            }
        }
        state
            .metrics
            .gc_due_backlog
            .store(backlog, Ordering::Relaxed);
        state
            .metrics
            .gc_parked_keys
            .store(parked, Ordering::Relaxed);
        if state.cfg.parsed_features.delete_mode == "audit" && backlog > 0 {
            state
                .metrics
                .delete_audit_mismatch_total
                .fetch_add(backlog, Ordering::Relaxed);
        }
        report.due_backlog = backlog;
    }
    {
        let mut map = state.namespaces.write().unwrap();
        let mut budget = max_purges;
        for (ns, st) in map.iter_mut() {
            if budget == 0 {
                break;
            }
            if st.truncated.is_some() {
                continue;
            }
            let mut local: Vec<String> = Vec::new();
            while budget > 0 {
                let next_durable = st
                    .durable_due_index
                    .first()
                    .cloned()
                    .filter(|(at_ms, _)| *at_ms <= threshold);
                let next_temp = st
                    .temp_due_index
                    .first()
                    .cloned()
                    .filter(|(at_ms, _)| *at_ms <= temp_threshold);
                let chosen = match (next_durable, next_temp) {
                    (None, None) => None,
                    (Some((at_ms, key)), None) => Some((at_ms, key, Durability::Durable)),
                    (None, Some((at_ms, key))) => Some((at_ms, key, Durability::Temp)),
                    (Some((da, dk)), Some((ta, tk))) => {
                        if (da, dk.as_str()) <= (ta, tk.as_str()) {
                            Some((da, dk, Durability::Durable))
                        } else {
                            Some((ta, tk, Durability::Temp))
                        }
                    }
                };
                let Some((at_ms, key, dur)) = chosen else {
                    break;
                };
                st.due_remove_for(&key, at_ms, dur);
                budget -= 1;
                if !st.gc_retry_due.is_empty() {
                    st.gc_retry_due.remove(&(at_ms, key.clone()));
                }
                let Some(obj) = st.objs.get(&key) else {
                    continue;
                };
                let ObjState::Tomb { at_ms: cur } = obj.state else {
                    continue;
                };
                if cur != at_ms {
                    continue;
                }
                let t_access = obj.t_access;
                let eff_grace = if dur == Durability::Temp {
                    temp_grace_ms
                } else {
                    grace_ms
                };
                if t_access > at_ms && now_ms.saturating_sub(t_access) < eff_grace {
                    if let Some(o) = st.objs.get_mut(&key) {
                        o.state = ObjState::Tomb { at_ms: t_access };
                    }
                    st.due_insert_for(&key, t_access, dur);
                    st.gc_sync_retry_at(&key, at_ms, t_access);
                    continue;
                }
                local.push(key);
            }
            // Retry entries whose backoff elapsed are eligible at at_ms
            // without another grace period (the original grace already ran).
            while budget > 0 && !st.gc_retry_due.is_empty() {
                let Some((at_ms, _)) = st.gc_retry_due.first() else {
                    break;
                };
                if *at_ms > now_ms {
                    break;
                }
                let (at_ms, key) = st.gc_retry_due.pop_first().unwrap();
                if st.gc_retry.get(&key).map(|r| r.next_at_ms) != Some(at_ms) {
                    continue;
                }
                let dur = st
                    .objs
                    .get(&key)
                    .map(|o| o.durability)
                    .unwrap_or(Durability::Durable);
                if !st.due_remove_for(&key, at_ms, dur) {
                    continue;
                }
                budget -= 1;
                let Some(obj) = st.objs.get(&key) else {
                    continue;
                };
                let ObjState::Tomb { at_ms: cur } = obj.state else {
                    continue;
                };
                if cur != at_ms {
                    continue;
                }
                let t_access = obj.t_access;
                let eff_grace = if dur == Durability::Temp {
                    temp_grace_ms
                } else {
                    grace_ms
                };
                if t_access > at_ms && now_ms.saturating_sub(t_access) < eff_grace {
                    if let Some(o) = st.objs.get_mut(&key) {
                        o.state = ObjState::Tomb { at_ms: t_access };
                    }
                    st.due_insert_for(&key, t_access, dur);
                    st.gc_sync_retry_at(&key, at_ms, t_access);
                    continue;
                }
                local.push(key);
            }
            if !local.is_empty() {
                due_groups.push((ns.clone(), local));
            }
        }
    }

    let mut poisoned_this_tick = 0u64;
    let mut captured_gens: HashMap<(String, String), u32> = HashMap::new();
    if let Some(store) = state.store.clone() {
        // CP-12: mark due tombstones Deleting and persist the delete intent
        // (v1 state or v2 WAL DEL_INTENT) before any S3 DELETE; recovered
        // intent entries are resumed without rewriting the intent.
        if !due_groups.is_empty() {
            let mut surviving: Vec<(String, Vec<String>)> = Vec::new();
            for (ns, keys) in std::mem::take(&mut due_groups) {
                let mut eligible: Vec<String> = Vec::new();
                let mut newly: Vec<(String, u32)> = Vec::new();
                {
                    let mut map = state.namespaces.write().unwrap();
                    let Some(st) = map.get_mut(&ns) else {
                        continue;
                    };
                    if st.truncated.is_some() {
                        continue;
                    }
                    for key in keys {
                        let Some(obj) = st.objs.get(&key) else {
                            continue;
                        };
                        if !matches!(obj.state, ObjState::Tomb { .. }) {
                            continue;
                        }
                        let gen = obj.gen;
                        let was_deleting = obj.deleting;
                        captured_gens.insert((ns.clone(), key.clone()), gen);
                        if let Some(o) = st.objs.get_mut(&key) {
                            o.deleting = true;
                        }
                        if !was_deleting {
                            newly.push((key.clone(), gen));
                        }
                        eligible.push(key);
                    }
                    if !newly.is_empty() {
                        // Advance seq silently (no client-visible delta) so the
                        // durable intent has a fresh position and v2 shard
                        // checkpoint keys never collide with older bytes.
                        st.seq = st.seq.saturating_add(1);
                        st.meta_dirty_gen = st.meta_dirty_gen.saturating_add(1);
                    }
                }
                if !newly.is_empty() {
                    if let Err(e) = persist_delete_intents(state, &ns, &newly, now_ms).await {
                        crate::logging::emit_auto(
                            "error",
                            format!("gc_delete_intent_persist_failed ns={ns} detail={e}"),
                        );
                        state
                            .metrics
                            .gc_delete_errors_total
                            .fetch_add(1, Ordering::Relaxed);
                        state
                            .metrics
                            .gc_delete_batch_errors_total
                            .fetch_add(1, Ordering::Relaxed);
                        report.delete_errors += 1;
                        let mut map = state.namespaces.write().unwrap();
                        if let Some(st) = map.get_mut(&ns) {
                            for (k, _g) in &newly {
                                if let Some(o) = st.objs.get_mut(k) {
                                    o.deleting = false;
                                }
                            }
                            for k in &eligible {
                                if let Some(o) = st.objs.get(k) {
                                    if let ObjState::Tomb { at_ms } = o.state {
                                        let dur = o.durability;
                                        st.due_insert_for(k, at_ms, dur);
                                    }
                                }
                            }
                        }
                        continue;
                    }
                }
                surviving.push((ns, eligible));
            }
            due_groups = surviving;
        }
        let batch_keys = state.cfg.gc_delete_batch_keys.clamp(1, 1000);
        // Resolve each due tombstone to the physical object key to delete.
        // Legacy chunks delete their own kv/ object; segment chunks delete
        // their shared segment object once (deduplicated) when no Present
        // chunk still references it, or just purge metadata when refs remain.
        // Batches are split per physical bucket (durable=main, temp=temp
        // bucket if set) and deduplicated object keys are reused for matching.
        let mut targets_vec: Vec<(String, DeleteTarget)> = Vec::new();
        let mut target_idx: HashMap<(String, String), usize> = HashMap::new();
        let mut immediate_purge: Vec<(usize, usize, u32)> = Vec::new();
        let seg_v1_unsafe = state.cfg.parsed_features.segment_v1_unsafe;
        {
            let map = state.namespaces.read().unwrap();
            for (gi, (ns, keys_vec)) in due_groups.iter().enumerate() {
                let st = map.get(ns);
                for (ki, k) in keys_vec.iter().enumerate() {
                    let obj = st.and_then(|st| st.objs.get(k));
                    let dur = obj.map(|o| o.durability).unwrap_or(Durability::Durable);
                    let seg = obj.map(|o| o.seg.as_str()).unwrap_or("");
                    let gen = captured_gens
                        .get(&(ns.clone(), k.clone()))
                        .copied()
                        .unwrap_or_else(|| obj.map(|o| o.gen).unwrap_or(0));
                    let reject = |k: &str| {
                        state
                            .metrics
                            .delete_key_rejected_total
                            .fetch_add(1, Ordering::Relaxed);
                        let k16: String = k.chars().take(16).collect();
                        crate::logging::emit_auto(
                            "error",
                            format!("delete_key_rejected{{ns={ns},key16={k16}}}"),
                        );
                    };
                    let (bucket, dkey) = if !seg.is_empty() {
                        // Old segment rows only clear directory metadata unless
                        // the unsafe segment switch is explicitly enabled.
                        if !seg_v1_unsafe {
                            immediate_purge.push((gi, ki, gen));
                            continue;
                        }
                        let refs = st.map(|st| st.seg_ref_count(seg)).unwrap_or(0);
                        if refs > 0 {
                            immediate_purge.push((gi, ki, gen));
                            continue;
                        }
                        match deletable_seg_key(ns, seg) {
                            Ok(dk) => (dur.bucket(&state.cfg).to_string(), dk),
                            Err(_) => {
                                reject(seg);
                                immediate_purge.push((gi, ki, gen));
                                continue;
                            }
                        }
                    } else {
                        let Some(raw) = object_key_for_kid(ns, k) else {
                            reject(k);
                            immediate_purge.push((gi, ki, gen));
                            continue;
                        };
                        match deletable_row_key(ns, &raw) {
                            Ok(dk) => (dur.bucket(&state.cfg).to_string(), dk),
                            Err(_) => {
                                reject(&raw);
                                immediate_purge.push((gi, ki, gen));
                                continue;
                            }
                        }
                    };
                    let dk = (bucket.clone(), dkey.as_str().to_string());
                    if let Some(&idx) = target_idx.get(&dk) {
                        targets_vec[idx].1.chunks.push((gi, ki, gen));
                    } else {
                        target_idx.insert(dk, targets_vec.len());
                        targets_vec.push((
                            bucket,
                            DeleteTarget {
                                obj_key: dkey,
                                chunks: vec![(gi, ki, gen)],
                            },
                        ));
                    }
                }
            }
            // Generation recheck (CP-12 still_deleting): only delete chunks
            // that are still the same Tomb incarnation with deleting=true.
            for (_, t) in targets_vec.iter_mut() {
                t.chunks.retain(|&(gi, ki, gen)| {
                    let (ns, keys_vec) = &due_groups[gi];
                    let k = &keys_vec[ki];
                    map.get(ns)
                        .and_then(|st| st.objs.get(k))
                        .map(|o| {
                            matches!(o.state, ObjState::Tomb { .. }) && o.deleting && o.gen == gen
                        })
                        .unwrap_or(false)
                });
            }
            targets_vec.retain(|(_, t)| !t.chunks.is_empty());
        }
        // Segment chunks whose segment is still referenced by another Present
        // chunk need no physical delete: purge just the chunk metadata.
        if !immediate_purge.is_empty() {
            let mut purged = 0u64;
            let mut purged_phys: Vec<f64> = Vec::new();
            {
                let mut map = state.namespaces.write().unwrap();
                for (gi, ki, gen) in immediate_purge {
                    let (ns, keys_vec) = &due_groups[gi];
                    let k = &keys_vec[ki];
                    if let Some(st) = map.get_mut(ns) {
                        if let Some(obj) = st.objs.get(k) {
                            if matches!(obj.state, ObjState::Tomb { .. })
                                && obj.deleting
                                && obj.gen == gen
                            {
                                let len = obj.len;
                                if st.purge_at(k, now_ms) {
                                    report.purged += 1;
                                    purged += 1;
                                    purged_phys.push(len as f64 * ec);
                                }
                            }
                        }
                    }
                }
            }
            if purged > 0 {
                for phys in purged_phys {
                    push_trash_pending(state, now_ms, phys);
                }
                state
                    .metrics
                    .delete_objects_total
                    .fetch_add(purged, Ordering::Relaxed);
                state
                    .metrics
                    .gc_purged_total
                    .fetch_add(purged, Ordering::Relaxed);
            }
        }
        let mut batches: Vec<DeleteBatch> = Vec::new();
        for (bucket, target) in targets_vec {
            let need_new = match batches.last() {
                Some(b) => b.bucket != bucket || b.targets.len() >= batch_keys,
                None => true,
            };
            if need_new {
                batches.push(DeleteBatch {
                    bucket: bucket.clone(),
                    targets: Vec::new(),
                });
            }
            batches.last_mut().unwrap().targets.push(target);
        }
        if !batches.is_empty() {
            let batch_count = batches.len() as u64;
            report.delete_batches += batch_count;
            state
                .metrics
                .gc_delete_batches_total
                .fetch_add(batch_count, Ordering::Relaxed);
            // Bounded in-flight concurrency: no namespaces lock is held while
            // awaiting S3; results are applied one batch at a time below.
            let concurrency = state.cfg.gc_delete_concurrency.max(1);
            // Owned job payloads keep the stream futures independent of the
            // batches slice (results are applied back via the batch index).
            let jobs: Vec<(usize, String, Vec<DeletableKey>)> = batches
                .iter()
                .enumerate()
                .map(|(bi, batch)| {
                    (
                        bi,
                        batch.bucket.clone(),
                        batch.targets.iter().map(|t| t.obj_key.clone()).collect(),
                    )
                })
                .collect();
            let _timeout = Duration::from_millis(state.cfg.s3_timeout_ms.max(1));
            let results = futures::stream::iter(jobs)
                .map(|(bi, bucket, keys)| async move {
                    let t0 = std::time::Instant::now();
                    // All data deletes go through delete_checked (audit +
                    // takeover quarantine guards, CP-01/CP-12).
                    let outcomes = delete_checked(state, &bucket, &keys).await;
                    (bi, outcomes, t0.elapsed())
                })
                .buffer_unordered(concurrency)
                .collect::<Vec<_>>()
                .await;
            let _ = &store;
            for (bi, outcomes, elapsed) in results {
                let batch = &batches[bi];
                state.metrics.gc_delete_seconds.observe(elapsed);
                for o in &outcomes {
                    let result = match o {
                        KeyOutcome::Deleted => "deleted",
                        KeyOutcome::Missing => "missing",
                        KeyOutcome::Denied(_) => "denied",
                        KeyOutcome::Unknown => "unknown",
                    };
                    state.metrics.gc_delete_result(result);
                }
                let all_unknown = !outcomes.is_empty()
                    && outcomes.iter().all(|o| matches!(o, KeyOutcome::Unknown));
                if all_unknown {
                    // Whole-batch error / timeout: back off every key in the
                    // batch instead of requeueing them at the head at at_ms.
                    report.delete_errors += 1;
                    state
                        .metrics
                        .gc_delete_batch_errors_total
                        .fetch_add(1, Ordering::Relaxed);
                    state
                        .metrics
                        .gc_delete_errors_total
                        .fetch_add(1, Ordering::Relaxed);
                    let mut poisoned = 0u64;
                    {
                        let mut map = state.namespaces.write().unwrap();
                        for target in &batch.targets {
                            for &(gi, ki, _gen) in &target.chunks {
                                let (ns, keys_vec) = &due_groups[gi];
                                let k = &keys_vec[ki];
                                if let Some(st) = map.get_mut(ns) {
                                    if st.gc_record_delete_failure_kind(k, now_ms, false) {
                                        poisoned += 1;
                                    }
                                }
                            }
                        }
                    }
                    if poisoned > 0 {
                        poisoned_this_tick += poisoned;
                        state
                            .metrics
                            .gc_poisoned_total
                            .fetch_add(poisoned, Ordering::Relaxed);
                    }
                } else {
                    let mut purged = 0u64;
                    let mut purged_phys: Vec<f64> = Vec::new();
                    let mut key_errors = 0u64;
                    let mut poisoned = 0u64;
                    {
                        let mut map = state.namespaces.write().unwrap();
                        for (target, outcome) in batch.targets.iter().zip(outcomes.iter()) {
                            let gone = matches!(outcome, KeyOutcome::Deleted | KeyOutcome::Missing);
                            if !gone {
                                key_errors += 1;
                                // A definite Denied result means the object is
                                // still there, so the tombstone may be revived;
                                // Unknown keeps deleting=true (request may have
                                // landed) and retries later.
                                let denied = matches!(outcome, KeyOutcome::Denied(_));
                                for &(gi, ki, _gen) in &target.chunks {
                                    let (ns, keys_vec) = &due_groups[gi];
                                    let k = &keys_vec[ki];
                                    if let Some(st) = map.get_mut(ns) {
                                        if denied {
                                            if let Some(o) = st.objs.get_mut(k) {
                                                o.deleting = false;
                                            }
                                        }
                                        if st.gc_record_delete_failure_kind(k, now_ms, denied) {
                                            poisoned += 1;
                                        }
                                    }
                                }
                                continue;
                            }
                            for &(gi, ki, gen) in &target.chunks {
                                let (ns, keys_vec) = &due_groups[gi];
                                let k = &keys_vec[ki];
                                if let Some(st) = map.get_mut(ns) {
                                    if let Some(obj) = st.objs.get(k) {
                                        if matches!(obj.state, ObjState::Tomb { .. })
                                            && obj.deleting
                                            && obj.gen == gen
                                        {
                                            let len = obj.len;
                                            if st.purge_at(k, now_ms) {
                                                report.purged += 1;
                                                purged += 1;
                                                purged_phys.push(len as f64 * ec);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if key_errors > 0 {
                        report.delete_errors += key_errors;
                        state
                            .metrics
                            .gc_delete_key_errors_total
                            .fetch_add(key_errors, Ordering::Relaxed);
                        state
                            .metrics
                            .gc_delete_errors_total
                            .fetch_add(key_errors, Ordering::Relaxed);
                    }
                    if poisoned > 0 {
                        poisoned_this_tick += poisoned;
                        state
                            .metrics
                            .gc_poisoned_total
                            .fetch_add(poisoned, Ordering::Relaxed);
                    }
                    for phys in purged_phys {
                        push_trash_pending(state, now_ms, phys);
                    }
                    state
                        .metrics
                        .delete_objects_total
                        .fetch_add(purged, Ordering::Relaxed);
                    state
                        .metrics
                        .gc_purged_total
                        .fetch_add(purged, Ordering::Relaxed);
                }
            }
        }
    }
    report.poisoned = poisoned_this_tick;

    // Namespace reclamation (empty, idle, not used by active instances).
    report.reclaimed_namespaces = reclaim_namespaces(state, now_ms).await;

    let (p, t) = {
        let map = state.namespaces.read().unwrap();
        let mut p = 0u64;
        let mut t = 0u64;
        for (ns, s) in map.iter() {
            p += s.present_count;
            t += s.tomb_count;
            state.update_ns_stats(
                ns,
                s.present_count,
                s.seq,
                state.persisted_snapshot_seq(ns).unwrap_or(0),
                state.persisted_state_seq(ns).unwrap_or(0),
            );
        }
        (p, t)
    };
    state.metrics.objects.store(p, Ordering::Relaxed);
    state.metrics.tombstones.store(t, Ordering::Relaxed);
    report
}

#[cfg(test)]
#[path = "tests/gc.rs"]
mod tests;
