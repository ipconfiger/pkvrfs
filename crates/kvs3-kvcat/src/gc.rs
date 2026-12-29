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

use crate::deleter::{delete_checked, delete_on, KeyOutcome};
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
    chunks: Vec<(usize, usize)>,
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

async fn effective_total(state: &KvcatState, usage_is_mock: bool) -> u64 {
    if usage_is_mock {
        return state
            .cfg
            .total_bytes
            .unwrap_or_else(|| state.cfg.total_capacity_bytes());
    }
    let measured = dwpd::statvfs_total(&state.cfg);
    match (state.cfg.total_bytes, measured) {
        (Some(c), Some(m)) if m > 0 => c.min(m),
        (Some(c), _) => c,
        (None, Some(m)) if m > 0 => m,
        _ => state.cfg.total_capacity_bytes(),
    }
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
    let ms = timeout_ms.max(1);
    let head = tokio::time::timeout(Duration::from_millis(ms), store.head(&bucket, &obj_key)).await;
    let h = match head {
        Ok(Ok(h)) => h,
        _ => return None,
    };
    if h.status == 404 {
        return Some(true);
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
    // Prefer HEAD metadata: only GET when the headers disagree or are unavailable.
    let hdr_len = h
        .headers
        .get("content-length")
        .and_then(|v| v.parse::<u32>().ok());
    let hdr_xx = h.headers.get("x-amz-meta-kv-xxh3").map(|s| s.as_str());
    let meta_usable = hdr_len.is_some() && hdr_xx.map(|s| !s.is_empty()).unwrap_or(false);
    if meta_usable {
        let len_match = hdr_len == Some(exp_len);
        let xx_match = hdr_xx
            .map(|s| exp_xx.is_empty() || s.eq_ignore_ascii_case(&exp_xx))
            .unwrap_or(false);
        if len_match && xx_match {
            return Some(false);
        }
    }
    let g = tokio::time::timeout(Duration::from_millis(ms), store.get(&bucket, &obj_key)).await;
    match g {
        Ok(Ok(resp)) if resp.status == 200 => {
            let len_bad = resp.body.len() as u32 != exp_len;
            let xx_bad = !exp_xx.is_empty() && xxh3_hex(&resp.body) != exp_xx;
            Some(len_bad || xx_bad)
        }
        Ok(Ok(resp)) if resp.status == 404 => Some(true),
        _ => None,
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
                let mut map = state.namespaces.write().unwrap();
                let tomb = map
                    .get_mut(&item.ns)
                    .map(|st| st.tombstone(&item.key, now_ms))
                    .unwrap_or(false);
                if tomb {
                    state.mark_dirty(&item.ns, now_ms);
                    state
                        .metrics
                        .verify_confirmed_total
                        .fetch_add(1, Ordering::Relaxed);
                    confirmed += 1;
                }
            }
            Some(false) => {
                state
                    .metrics
                    .verify_rejected_total
                    .fetch_add(1, Ordering::Relaxed);
                rejected += 1;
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
                eprintln!(
                    "kvs3-kvcat warning: reclaim ns {ns} meta delete incomplete: {:?}",
                    outcomes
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
        eprintln!(
            "kvs3-kvcat warning: usage {usage:.3} differs from accounted {:+.3} by >5%",
            report.accounted_ratio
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
    let mut per_ns: HashMap<String, Vec<String>> = HashMap::new();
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
            let cap = interim_ttl_cap(row_bytes, state.cfg.w_avg(), state.cfg.temp_grace_s);
            let eff_ttl_s = state.cfg.temp_ttl_s.min(cap);
            if eff_ttl_s < state.cfg.temp_ttl_s {
                let mut warn = state.ttl_warn_last.lock().unwrap();
                let last = warn.get(ns).copied().unwrap_or(0);
                if last == 0 || now_ms.saturating_sub(last) >= 3_600_000 {
                    warn.insert(ns.clone(), now_ms);
                    drop(warn);
                    eprintln!(
                        "kvs3-kvcat warning: TTL_DELETE_RATE ns={ns} configured_ttl_s={} effective_ttl_s={eff_ttl_s} row_bytes={row_bytes}",
                        state.cfg.temp_ttl_s
                    );
                }
            }
            let cutoff = now_ms.saturating_sub(eff_ttl_s.saturating_mul(1000));
            while remaining > 0 {
                let Some((t_store, key)) = st.temp_index.first().cloned() else {
                    break;
                };
                if t_store > cutoff {
                    break;
                }
                match st.apply_tombstone(&key, now_ms) {
                    Some(len) => {
                        freed += len as f64 * ec;
                        tombstoned += 1;
                        remaining -= 1;
                        per_ns.entry(ns.clone()).or_default().push(key);
                    }
                    None => {
                        st.temp_index.remove(&(t_store, key));
                    }
                }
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
                    Some(st) => st.apply_tombstone(&key, now_ms),
                    None => None,
                };
                match len {
                    Some(len) => {
                        freed += len as f64 * ec;
                        tombstoned += 1;
                        evict_tombstoned += 1;
                        per_ns.entry(ns).or_default().push(key);
                    }
                    None => {
                        if let Some(st) = map.get_mut(&ns) {
                            st.leaf_index.remove(&(_order, _ta, key));
                        }
                    }
                }
            }
        }
        if exhausted && evict_tombstoned < max_tombs as u64 {
            evicting = false;
        }
    }
    if !per_ns.is_empty() {
        let dirty_names: Vec<String> = per_ns.keys().cloned().collect();
        {
            let mut map = state.namespaces.write().unwrap();
            for (ns, removes) in per_ns {
                if let Some(st) = map.get_mut(&ns) {
                    st.append_delta(vec![], removes);
                }
            }
        }
        for ns in dirty_names {
            state.mark_dirty(&ns, now_ms);
        }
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
            // child_count entries are removed by parent_dec when they reach 0,
            // so no O(children) retain scan is needed here.
        }
    }

    // Collect at most gc_max_purges_per_tick due tombstones, grouped by ns so
    // each item does not clone its namespace name.
    let max_purges = state.cfg.gc_max_purges_per_tick.max(1);
    let mut due_groups: Vec<(String, Vec<String>)> = Vec::new();
    let threshold = now_ms.saturating_sub(grace_ms);
    let temp_threshold = now_ms.saturating_sub(temp_grace_ms);
    {
        // Due backlog gauge across all namespaces (normal due tombstones plus
        // retry-due entries whose backoff elapsed).
        let map = state.namespaces.read().unwrap();
        let mut backlog = 0u64;
        for st in map.values() {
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
    if let Some(store) = state.store.clone() {
        let batch_keys = state.cfg.gc_delete_batch_keys.clamp(1, 1000);
        // Resolve each due tombstone to the physical object key to delete.
        // Legacy chunks delete their own kv/ object; segment chunks delete
        // their shared segment object once (deduplicated) when no Present
        // chunk still references it, or just purge metadata when refs remain.
        // Batches are split per physical bucket (durable=main, temp=temp
        // bucket if set) and deduplicated object keys are reused for matching.
        let mut targets_vec: Vec<(String, DeleteTarget)> = Vec::new();
        let mut target_idx: HashMap<(String, String), usize> = HashMap::new();
        let mut immediate_purge: Vec<(usize, usize)> = Vec::new();
        let seg_v1_unsafe = state.cfg.parsed_features.segment_v1_unsafe;
        {
            let map = state.namespaces.read().unwrap();
            for (gi, (ns, keys_vec)) in due_groups.iter().enumerate() {
                let st = map.get(ns);
                for (ki, k) in keys_vec.iter().enumerate() {
                    let obj = st.and_then(|st| st.objs.get(k));
                    let dur = obj.map(|o| o.durability).unwrap_or(Durability::Durable);
                    let seg = obj.map(|o| o.seg.as_str()).unwrap_or("");
                    let reject = |k: &str| {
                        state
                            .metrics
                            .delete_key_rejected_total
                            .fetch_add(1, Ordering::Relaxed);
                        let k16: String = k.chars().take(16).collect();
                        eprintln!("delete_key_rejected{{ns={ns},key16={k16}}}");
                    };
                    let (bucket, dkey) = if !seg.is_empty() {
                        // Old segment rows only clear directory metadata unless
                        // the unsafe segment switch is explicitly enabled.
                        if !seg_v1_unsafe {
                            immediate_purge.push((gi, ki));
                            continue;
                        }
                        let refs = st.map(|st| st.seg_ref_count(seg)).unwrap_or(0);
                        if refs > 0 {
                            immediate_purge.push((gi, ki));
                            continue;
                        }
                        match deletable_seg_key(ns, seg) {
                            Ok(dk) => (dur.bucket(&state.cfg).to_string(), dk),
                            Err(_) => {
                                reject(seg);
                                immediate_purge.push((gi, ki));
                                continue;
                            }
                        }
                    } else {
                        let Some(raw) = object_key_for_kid(ns, k) else {
                            reject(k);
                            immediate_purge.push((gi, ki));
                            continue;
                        };
                        match deletable_row_key(ns, &raw) {
                            Ok(dk) => (dur.bucket(&state.cfg).to_string(), dk),
                            Err(_) => {
                                reject(&raw);
                                immediate_purge.push((gi, ki));
                                continue;
                            }
                        }
                    };
                    let dk = (bucket.clone(), dkey.as_str().to_string());
                    if let Some(&idx) = target_idx.get(&dk) {
                        targets_vec[idx].1.chunks.push((gi, ki));
                    } else {
                        target_idx.insert(dk, targets_vec.len());
                        targets_vec.push((
                            bucket,
                            DeleteTarget {
                                obj_key: dkey,
                                chunks: vec![(gi, ki)],
                            },
                        ));
                    }
                }
            }
        }
        // Segment chunks whose segment is still referenced by another Present
        // chunk need no physical delete: purge just the chunk metadata.
        if !immediate_purge.is_empty() {
            let mut purged = 0u64;
            let mut purged_phys: Vec<f64> = Vec::new();
            {
                let mut map = state.namespaces.write().unwrap();
                for (gi, ki) in immediate_purge {
                    let (ns, keys_vec) = &due_groups[gi];
                    let k = &keys_vec[ki];
                    if let Some(st) = map.get_mut(ns) {
                        if let Some(obj) = st.objs.get(k) {
                            if matches!(obj.state, ObjState::Tomb { .. }) {
                                let len = obj.len;
                                if st.purge(k) {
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
            let timeout = Duration::from_millis(state.cfg.s3_timeout_ms.max(1));
            let results = futures::stream::iter(jobs)
                .map(|(bi, bucket, keys)| {
                    let store = store.clone();
                    async move {
                        let t0 = std::time::Instant::now();
                        let outcomes = delete_on(store.as_ref(), timeout, &bucket, &keys).await;
                        (bi, outcomes, t0.elapsed())
                    }
                })
                .buffer_unordered(concurrency)
                .collect::<Vec<_>>()
                .await;
            for (bi, outcomes, elapsed) in results {
                let batch = &batches[bi];
                state.metrics.gc_delete_seconds.observe(elapsed);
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
                            for &(gi, ki) in &target.chunks {
                                let (ns, keys_vec) = &due_groups[gi];
                                let k = &keys_vec[ki];
                                if let Some(st) = map.get_mut(ns) {
                                    if st.gc_record_delete_failure(k, now_ms) {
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
                                // Exponential backoff reschedule in the
                                // future (and poison isolation after repeated
                                // failures) for every chunk whose physical
                                // delete depends on this object key.
                                for &(gi, ki) in &target.chunks {
                                    let (ns, keys_vec) = &due_groups[gi];
                                    let k = &keys_vec[ki];
                                    if let Some(st) = map.get_mut(ns) {
                                        if st.gc_record_delete_failure(k, now_ms) {
                                            poisoned += 1;
                                        }
                                    }
                                }
                                continue;
                            }
                            for &(gi, ki) in &target.chunks {
                                let (ns, keys_vec) = &due_groups[gi];
                                let k = &keys_vec[ki];
                                if let Some(st) = map.get_mut(ns) {
                                    if let Some(obj) = st.objs.get(k) {
                                        if matches!(obj.state, ObjState::Tomb { .. }) {
                                            let len = obj.len;
                                            if st.purge(k) {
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
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use kvs3_common::key::{key_id, object_key, OffloadKey};
    use kvs3_common::proto::ObjMeta;
    use kvs3_common::s3::memory::MemoryStore;
    use kvs3_common::s3::ObjectStore;

    use crate::config::Config;
    use crate::state::Class;

    fn cfg(total: u64) -> Config {
        let mut c = Config {
            s3_endpoint: "http://127.0.0.1:9100".into(),
            s3_bucket: "kv".into(),
            kvcat_meta_bucket: "meta".into(),
            total_bytes: Some(total),
            grace_s: 60,
            ..Default::default()
        };
        c.parsed_features.segment_v1_unsafe = true;
        c
    }

    fn ck(name: &str) -> String {
        let mut h = [0u8; 32];
        let b = name.as_bytes();
        for (i, v) in h.iter_mut().enumerate() {
            *v = b[i % b.len().max(1)].wrapping_add((i as u8).wrapping_mul(17));
        }
        key_id(&h, 0).unwrap()
    }

    fn ck_obj(name: &str) -> String {
        object_key_for_kid("n", &ck(name)).unwrap()
    }

    fn meta(key: &str, parent: &str, len: u32, class: &str) -> ObjMeta {
        ObjMeta {
            key: key.into(),
            len,
            pos: 1,
            parent: parent.into(),
            class: class.into(),
            xxh3: "aa".into(),
            durability: String::new(),
            seg: String::new(),
            seg_off: 0,
            mac: String::new(),
        }
    }

    async fn seed(state: &KvcatState, objs: &[ObjMeta]) {
        let keys: Vec<String> = objs.iter().map(|o| o.key.clone()).collect();
        state.claim("n", "i", 60, &keys, 0);
        state.publish("n", "i", objs, 10);
    }

    #[test]
    fn interim_ttl_cap_formula() {
        let w = 995_700_000.0;
        assert_eq!(interim_ttl_cap(1_835_008, w, 60), 415);
        assert_eq!(interim_ttl_cap(16 * 1_048_576, w, 60), 3600);
        assert_eq!(interim_ttl_cap(20 * 1_048_576, w, 60), 3600);
    }

    #[tokio::test]
    async fn hysteresis_watermarks() {
        let store = Arc::new(MemoryStore::new());
        let state = KvcatState::new(cfg(1000), Some(store));
        state.ensure_ns("n");
        *state.mock_usage_override.lock().unwrap() = Some(0.80);
        let r = gc_tick(&state, 1000).await;
        assert_eq!(r.usage, 0.80);
        assert!(state.namespaces.read().unwrap()["n"].write_enabled);
        *state.mock_usage_override.lock().unwrap() = Some(0.93);
        let r = gc_tick(&state, 2000).await;
        assert!(r.cross_check_warning);
        assert!(!state.namespaces.read().unwrap()["n"].write_enabled);
        *state.mock_usage_override.lock().unwrap() = Some(0.80);
        gc_tick(&state, 3000).await;
        assert!(state.namespaces.read().unwrap()["n"].write_enabled);
        *state.mock_usage_override.lock().unwrap() = Some(0.88);
        gc_tick(&state, 4000).await;
        assert!(state.namespaces.read().unwrap()["n"].write_enabled);
        *state.mock_usage_override.lock().unwrap() = Some(0.93);
        gc_tick(&state, 5000).await;
        assert!(!state.namespaces.read().unwrap()["n"].write_enabled);
    }

    #[tokio::test]
    async fn leaf_first_lru_and_class_order() {
        let store = Arc::new(MemoryStore::new());
        let state = KvcatState::new(cfg(1000), Some(store.clone()));
        seed(
            &state,
            &[
                meta("root", "-", 10, "auto"),
                meta("child", "root", 10, "auto"),
                meta("sess", "-", 10, "session"),
                meta("shared", "-", 10, "shared"),
            ],
        )
        .await;
        *state.mock_usage_override.lock().unwrap() = Some(0.86);
        let r = gc_tick(&state, 5000).await;
        // Parent becomes a leaf when its child is tombstoned and enters the
        // same tick's heap; all four leaves are evicted in class/LRU order.
        assert_eq!(r.tombstoned, 4);
        {
            let map = state.namespaces.read().unwrap();
            let ns = map.get("n").unwrap();
            assert!(matches!(ns.objs["child"].state, ObjState::Tomb { .. }));
            assert!(matches!(ns.objs["root"].state, ObjState::Tomb { .. }));
            // One merged delta for this tick.
            let last = ns.log.back().unwrap();
            assert_eq!(last.removes.len(), 4);
        }
        // Next tick: no leaves remain; pending-tomb bytes are excluded.
        let r2 = gc_tick(&state, 6000).await;
        assert_eq!(r2.tombstoned, 0);
        let map = state.namespaces.read().unwrap();
        let ns = map.get("n").unwrap();
        assert!(matches!(ns.objs["root"].state, ObjState::Tomb { .. }));
        let order: Vec<String> = ns
            .log
            .iter()
            .flat_map(|d| d.removes.iter().cloned())
            .take(4)
            .collect();
        // class order: auto (child, root) then session then shared; root enters
        // the leaf index as soon as child is tombstoned within the same tick.
        assert_eq!(order[0], "child");
        assert_eq!(order[1], "root");
        assert_eq!(order[2], "sess");
        assert_eq!(order[3], "shared");
    }

    #[tokio::test]
    async fn grace_period_and_delete_for_tombstones() {
        let store = Arc::new(MemoryStore::new());
        let state = KvcatState::new(cfg(1_000_000), Some(store.clone()));
        let h1 = vec![1u8; 32];
        let h2 = vec![2u8; 32];
        let k1 = key_id(&h1, 0).unwrap();
        let k2 = key_id(&h2, 0).unwrap();
        let obj1 = object_key("n", &h1, 0).unwrap();
        let obj2 = object_key("n", &h2, 0).unwrap();
        let _ = OffloadKey {
            block_hash: h1.clone(),
            group_idx: 0,
        };
        seed(
            &state,
            &[meta(&k1, "-", 10, "auto"), meta(&k2, "-", 10, "auto")],
        )
        .await;
        let _ = store
            .put("kv", &obj1, b"x", &BTreeMap::new())
            .await
            .unwrap();
        let _ = store
            .put("kv", &obj2, b"y", &BTreeMap::new())
            .await
            .unwrap();
        state
            .namespaces
            .write()
            .unwrap()
            .get_mut("n")
            .unwrap()
            .tombstone(&k1, 1000);
        state
            .namespaces
            .write()
            .unwrap()
            .get_mut("n")
            .unwrap()
            .tombstone(&k2, 1000);
        *state.mock_usage_override.lock().unwrap() = Some(0.1);
        let r = gc_tick(&state, 2000).await;
        assert_eq!(r.purged, 0);
        assert!(state.namespaces.read().unwrap()["n"].objs.contains_key(&k1));
        let mut rep = kvs3_common::proto::ReportRequest::default();
        rep.access.push(k2.clone());
        state.report("n", &rep, 3000);
        let r = gc_tick(&state, 61_000).await;
        assert_eq!(r.purged, 1);
        assert!(!state.namespaces.read().unwrap()["n"].objs.contains_key(&k1));
        assert!(state.namespaces.read().unwrap()["n"].objs.contains_key(&k2));
        let r = gc_tick(&state, 63_000).await;
        assert_eq!(r.purged, 1);
        assert!(state.namespaces.read().unwrap()["n"].objs.is_empty());
        assert_eq!(
            state.metrics.delete_objects_total.load(Ordering::Relaxed),
            2
        );
        assert_eq!(store.get_sync("kv", &obj1), None);
        assert_eq!(store.get_sync("kv", &obj2), None);
        assert_eq!(
            state.metrics.grace_violation_total.load(Ordering::Relaxed),
            0
        );
    }

    #[tokio::test]
    async fn verify_pending_absent_and_corrupt_before_tombstone() {
        let store = Arc::new(MemoryStore::new());
        let state = KvcatState::new(cfg(1_000_000), Some(store.clone()));
        let h1 = vec![1u8; 32];
        let h2 = vec![2u8; 32];
        let k1 = key_id(&h1, 0).unwrap();
        let k2 = key_id(&h2, 0).unwrap();
        let obj2 = object_key("n", &h2, 0).unwrap();
        let mut m2 = meta(&k2, "-", 3, "auto");
        m2.xxh3 = kvs3_common::xxh3::xxh3_hex(b"abc");
        seed(&state, &[meta(&k1, "-", 3, "auto"), m2]).await;
        // obj1 is missing in S3 -> HEAD 404 confirms tombstone.
        // obj2 exists with matching bytes -> absent report is rejected.
        let _ = store
            .put("kv", &obj2, b"abc", &BTreeMap::new())
            .await
            .unwrap();
        let mut rep = kvs3_common::proto::ReportRequest::default();
        rep.absent.push(kvs3_common::proto::AbsentReport {
            key: k1.clone(),
            reason: "404".into(),
        });
        rep.absent.push(kvs3_common::proto::AbsentReport {
            key: k2.clone(),
            reason: "404".into(),
        });
        state.report("n", &rep, 1000);
        {
            let map = state.namespaces.read().unwrap();
            assert!(matches!(map["n"].objs[&k1].state, ObjState::Present));
            assert_eq!(state.pending_verify.lock().unwrap().len(), 2);
        }
        let (confirmed, rejected) = verify_pending_tombstones(&state, 2000).await;
        assert_eq!((confirmed, rejected), (1, 1));
        {
            let map = state.namespaces.read().unwrap();
            assert!(matches!(map["n"].objs[&k1].state, ObjState::Tomb { .. }));
            assert!(matches!(map["n"].objs[&k2].state, ObjState::Present));
        }
        // Corrupt report with matching body is rejected.
        let mut rep2 = kvs3_common::proto::ReportRequest::default();
        rep2.corrupt.push(kvs3_common::proto::AbsentReport {
            key: k2.clone(),
            reason: "xxh3".into(),
        });
        state.report("n", &rep2, 2000);
        let (_, rejected) = verify_pending_tombstones(&state, 2100).await;
        assert_eq!(rejected, 1);
        // Tampered body confirms tombstone.
        let _ = store
            .put("kv", &obj2, b"xyz", &BTreeMap::new())
            .await
            .unwrap();
        state.report("n", &rep2, 2200);
        let (confirmed, _) = verify_pending_tombstones(&state, 2300).await;
        assert_eq!(confirmed, 1);
    }

    #[tokio::test]
    async fn gc_without_store_and_delete_errors() {
        let k = ck("k");
        let state = KvcatState::new(cfg(1000), None);
        seed(&state, &[meta(&k, "-", 10, "auto")]).await;
        state
            .namespaces
            .write()
            .unwrap()
            .get_mut("n")
            .unwrap()
            .tombstone(&k, 0);
        *state.mock_usage_override.lock().unwrap() = Some(0.1);
        let r = gc_tick(&state, 100_000).await;
        assert_eq!(r.purged, 0);
        assert!(state.namespaces.read().unwrap()["n"].objs.contains_key(&k));

        struct FailStore;
        #[async_trait::async_trait]
        impl ObjectStore for FailStore {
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
                _: &BTreeMap<String, String>,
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
                Ok(kvs3_common::s3::DeleteResult {
                    status: 500,
                    deleted: vec![],
                    errors: vec![],
                })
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
        let state2 = KvcatState::new(cfg(1000), Some(Arc::new(FailStore)));
        seed(&state2, &[meta(&k, "-", 10, "auto")]).await;
        state2
            .namespaces
            .write()
            .unwrap()
            .get_mut("n")
            .unwrap()
            .tombstone(&k, 0);
        *state2.mock_usage_override.lock().unwrap() = Some(0.1);
        let r = gc_tick(&state2, 100_000).await;
        assert_eq!(r.delete_errors, 1);
        assert!(state2.namespaces.read().unwrap()["n"].objs.contains_key(&k));
        assert_eq!(Class::Auto.as_str(), "auto");
    }
    fn assert_ns_invariants(st: &crate::state::NsState) {
        let mut pc = 0u64;
        let mut tc = 0u64;
        let mut pb = 0u64;
        let mut tb = 0u64;
        let mut present_keys = std::collections::BTreeSet::new();
        let mut due = std::collections::BTreeSet::new();
        let mut cc: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
        for (k, o) in &st.objs {
            match o.state {
                ObjState::Present => {
                    pc += 1;
                    pb += o.len as u64;
                    present_keys.insert(k.clone());
                    if !o.parent.is_empty() && o.parent != "-" {
                        *cc.entry(o.parent.clone()).or_insert(0) += 1;
                    }
                }
                ObjState::Tomb { at_ms } => {
                    tc += 1;
                    tb += o.len as u64;
                    due.insert((at_ms, k.clone()));
                }
            }
        }
        let mut leaf = std::collections::BTreeSet::new();
        for (k, o) in &st.objs {
            if matches!(o.state, ObjState::Present) && cc.get(k).copied().unwrap_or(0) == 0 {
                leaf.insert((o.class.order(), o.t_access, k.clone()));
            }
        }
        assert_eq!(st.present_count, pc);
        assert_eq!(st.tomb_count, tc);
        assert_eq!(st.present_bytes, pb);
        assert_eq!(st.tomb_bytes, tb);
        assert_eq!(st.present_keys, present_keys);
        assert_eq!(st.due_index, due);
        assert_eq!(st.leaf_index, leaf);
        assert_eq!(st.child_count, cc);
    }

    fn lcg_next(seed: &mut u64) -> u64 {
        *seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (*seed >> 33) & 0x7fff_ffff
    }

    #[test]
    fn random_operations_match_reference_invariants() {
        for seed in 1u64..12 {
            let s = KvcatState::new(cfg(1_000_000), None);
            s.ensure_ns("n");
            let mut r = seed;
            for step in 0..200u64 {
                let k = format!("k{}", lcg_next(&mut r) % 20);
                let parent = {
                    let p = lcg_next(&mut r) % 21;
                    if p == 20 {
                        "-".to_string()
                    } else {
                        let pk = format!("k{}", p);
                        if pk == k {
                            "-".to_string()
                        } else {
                            pk
                        }
                    }
                };
                let class = match lcg_next(&mut r) % 3 {
                    0 => "auto",
                    1 => "session",
                    _ => "shared",
                };
                let len = (lcg_next(&mut r) % 500 + 1) as u32;
                let op = lcg_next(&mut r) % 10;
                let now = step * 10 + 1;
                match op {
                    0..=4 => {
                        let mut m = meta(&k, &parent, len, class);
                        m.xxh3 = format!("{:016x}", lcg_next(&mut r));
                        let mut map = s.namespaces.write().unwrap();
                        let st = map.get_mut("n").unwrap();
                        st.insert_present(&k, &m, now, now);
                        assert_ns_invariants(st);
                    }
                    5..=6 => {
                        let mut map = s.namespaces.write().unwrap();
                        let st = map.get_mut("n").unwrap();
                        st.tombstone(&k, now);
                        assert_ns_invariants(st);
                    }
                    7 => {
                        let mut map = s.namespaces.write().unwrap();
                        let st = map.get_mut("n").unwrap();
                        st.purge(&k);
                        assert_ns_invariants(st);
                    }
                    _ => {
                        let rep = kvs3_common::proto::ReportRequest {
                            access: vec![k],
                            ..Default::default()
                        };
                        s.report("n", &rep, now);
                        let map = s.namespaces.read().unwrap();
                        assert_ns_invariants(map.get("n").unwrap());
                    }
                }
            }
        }
    }

    fn reference_evictions(
        objs: &std::collections::HashMap<String, (u8, u64, u32, String, bool)>,
        need: f64,
        ec: f64,
    ) -> Vec<String> {
        // (class_order, t_access, len, parent, present)
        let mut state = objs.clone();
        let mut chosen = Vec::new();
        let mut freed = 0.0;
        while freed < need {
            let mut child_count: std::collections::HashMap<String, u32> =
                std::collections::HashMap::new();
            for (_c, _t, _l, parent, present) in state.values() {
                if *present && !parent.is_empty() && parent != "-" {
                    *child_count.entry(parent.clone()).or_insert(0) += 1;
                }
            }
            let mut best: Option<(u8, u64, String)> = None;
            for (k, (c, t, _l, _p, present)) in state.iter() {
                if *present && child_count.get(k).copied().unwrap_or(0) == 0 {
                    let cand = (*c, *t, k.clone());
                    if best.as_ref().map(|b| cand < *b).unwrap_or(true) {
                        best = Some(cand);
                    }
                }
            }
            let Some((_, _, key)) = best else {
                break;
            };
            let entry = state.get_mut(&key).unwrap();
            entry.4 = false;
            freed += entry.2 as f64 * ec;
            chosen.push(key);
        }
        chosen
    }

    #[tokio::test]
    async fn eviction_matches_reference_model_with_parent_heap() {
        let store = Arc::new(MemoryStore::new());
        let s = KvcatState::new(cfg(100_000), Some(store));
        s.ensure_ns("n");
        let mut r = 7u64;
        let mut ref_objs: std::collections::HashMap<String, (u8, u64, u32, String, bool)> =
            std::collections::HashMap::new();
        // A small forest plus independent objects with random classes/times.
        for i in 0..60u64 {
            let key = format!("k{}", i);
            let parent = if i >= 10 {
                let p = lcg_next(&mut r) % i;
                format!("k{}", p)
            } else {
                "-".to_string()
            };
            let class = (lcg_next(&mut r) % 3) as u8;
            let t_access = 100 + (lcg_next(&mut r) % 500);
            let len = 100u32;
            let class_str = match class {
                0 => "auto",
                1 => "session",
                _ => "shared",
            };
            let mut m = meta(&key, &parent, len, class_str);
            m.xxh3 = format!("{:016x}", i);
            {
                let mut map = s.namespaces.write().unwrap();
                map.get_mut("n")
                    .unwrap()
                    .insert_present(&key, &m, t_access, t_access);
            }
            ref_objs.insert(key, (class, t_access, len, parent, true));
        }
        *s.mock_usage_override.lock().unwrap() = Some(0.90);
        let ec = s.cfg.ec_factor();
        let need = (0.90 - s.cfg.lw) * 100_000.0;
        let expected = reference_evictions(&ref_objs, need, ec);
        let before: std::collections::HashSet<String> = {
            let map = s.namespaces.read().unwrap();
            map.get("n").unwrap().objs.keys().cloned().collect()
        };
        let report = gc_tick(&s, 1000).await;
        // now_ms is far below t_access+grace, so nothing is purged in this tick.
        let after_tomb: std::collections::HashSet<String> = {
            let map = s.namespaces.read().unwrap();
            map.get("n")
                .unwrap()
                .objs
                .iter()
                .filter(|(_, o)| matches!(o.state, ObjState::Tomb { .. }))
                .map(|(k, _)| k.clone())
                .collect()
        };
        let expected_set: std::collections::HashSet<String> = expected.into_iter().collect();
        assert_eq!(after_tomb, expected_set);
        assert_eq!(report.tombstoned as usize, after_tomb.len());
        assert!(after_tomb.len() <= before.len());
        let map = s.namespaces.read().unwrap();
        assert_ns_invariants(map.get("n").unwrap());
    }

    #[tokio::test]
    async fn gc_single_delta_purge_no_delta_and_capacity() {
        let store = Arc::new(MemoryStore::new());
        let cfg0 = cfg(1000);
        let s = KvcatState::new(cfg0, Some(store.clone()));
        let k1 = key_id(&[1u8; 32], 0).unwrap();
        let k2 = key_id(&[2u8; 32], 0).unwrap();
        let k3 = key_id(&[3u8; 32], 0).unwrap();
        seed(
            &s,
            &[
                meta(&k1, "-", 10, "auto"),
                meta(&k2, "-", 10, "auto"),
                meta(&k3, "-", 10, "auto"),
            ],
        )
        .await;
        for h in [1u8, 2u8, 3u8] {
            let ok = object_key("n", &[h; 32], 0).unwrap();
            let _ = store.put("kv", &ok, b"x", &BTreeMap::new()).await.unwrap();
        }
        let seq_before = s.namespaces.read().unwrap()["n"].seq;
        *s.mock_usage_override.lock().unwrap() = Some(0.90);
        let r = gc_tick(&s, 1000).await;
        assert_eq!(r.tombstoned, 3);
        {
            let map = s.namespaces.read().unwrap();
            let st = map.get("n").unwrap();
            assert_eq!(st.seq, seq_before + 1);
            assert_eq!(st.log.len(), 4); // 3 publish deltas + 1 merged remove delta
            let last = st.log.back().unwrap();
            assert_eq!(last.removes.len(), 3);
        }
        // After grace, purge does not append to the delta log.
        *s.mock_usage_override.lock().unwrap() = Some(0.1);
        let r2 = gc_tick(&s, 1000 + 61_000).await;
        assert_eq!(r2.purged, 3);
        {
            let map = s.namespaces.read().unwrap();
            let st = map.get("n").unwrap();
            assert_eq!(st.seq, seq_before + 1);
            assert_eq!(st.log.len(), 4);
            assert_eq!(st.tombstone_count(), 0);
        }

        // delta_log_capacity is honored from config.
        let mut c2 = cfg(1_000_000);
        c2.delta_log_capacity = 4;
        let s2 = KvcatState::new(c2, None);
        seed(&s2, &[meta("a", "-", 1, "auto")]).await;
        for i in 0..6 {
            let mut m = meta(&format!("b{i}"), "-", 1, "auto");
            m.xxh3 = format!("{:016x}", i + 1);
            let _ = s2.publish("n", "i", &[m], 100 + i);
        }
        let st = &s2.namespaces.read().unwrap()["n"];
        assert_eq!(st.log.len(), 4);
        assert_eq!(s2.delta("n", 0).unwrap_err().error, "too_far_behind");
    }

    #[tokio::test]
    async fn trash_lag_prevents_over_eviction() {
        let store = Arc::new(MemoryStore::new());
        let mut c = cfg(10_000);
        c.grace_s = 1;
        c.trash_grace_s = 300;
        let s = KvcatState::new(c, Some(store.clone()));
        let mut objs = Vec::new();
        for i in 0..150u32 {
            let hash = vec![(i % 250) as u8; 32];
            let kid = key_id(&hash, i).unwrap();
            let ok = object_key("n", &hash, i).unwrap();
            store.put_sync("kv", &ok, b"0123456789".to_vec(), BTreeMap::new());
            objs.push(meta(&kid, "-", 10, "auto"));
        }
        seed(&s, &objs).await;
        *s.mock_usage_override.lock().unwrap() = Some(0.90);
        let r = gc_tick(&s, 10_000).await;
        assert!(r.tombstoned > 0);
        let first_tombs = r.tombstoned;
        // Next tick after grace purges the tombstoned objects; mock usage stays
        // high because trash reclamation lags.
        let r2 = gc_tick(&s, 12_000).await;
        assert_eq!(r2.purged, first_tombs);
        // Trash pending bytes are subtracted from need: no additional eviction.
        let r3 = gc_tick(&s, 13_000).await;
        assert!(r3.trash_pending_phys > 0.0);
        assert_eq!(r3.tombstoned, 0);
        assert_eq!(
            s.namespaces.read().unwrap()["n"].present_count(),
            150 - first_tombs
        );
        // Observed usage drop clears pending trash.
        *s.mock_usage_override.lock().unwrap() = Some(0.10);
        let r4 = gc_tick(&s, 14_000).await;
        assert_eq!(r4.trash_pending_phys, 0.0);
    }

    #[tokio::test]
    async fn verify_head_priority_and_gc_tick_independent() {
        struct RecStore {
            head_status: u16,
            head_xxh3: String,
            body: Vec<u8>,
            gets: std::sync::atomic::AtomicUsize,
            heads: std::sync::atomic::AtomicUsize,
            list_fail: bool,
        }
        #[async_trait::async_trait]
        impl ObjectStore for RecStore {
            async fn get(
                &self,
                _: &str,
                _: &str,
            ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
                self.gets.fetch_add(1, Ordering::SeqCst);
                let mut headers = BTreeMap::new();
                headers.insert("content-length".into(), self.body.len().to_string());
                Ok(kvs3_common::s3::GetObject {
                    status: 200,
                    headers,
                    body: self.body.clone(),
                    chunked: false,
                })
            }
            async fn put(
                &self,
                _: &str,
                _: &str,
                _: &[u8],
                _: &BTreeMap<String, String>,
            ) -> Result<kvs3_common::s3::PutObjectResult, kvs3_common::s3::StoreError> {
                Err(kvs3_common::s3::StoreError::Http("x".into()))
            }
            async fn head(
                &self,
                _: &str,
                _: &str,
            ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
                self.heads.fetch_add(1, Ordering::SeqCst);
                let mut headers = BTreeMap::new();
                headers.insert("content-length".into(), "100".into());
                headers.insert("x-amz-meta-kv-xxh3".into(), self.head_xxh3.clone());
                Ok(kvs3_common::s3::GetObject {
                    status: self.head_status,
                    headers,
                    body: vec![],
                    chunked: false,
                })
            }
            async fn delete_objects(
                &self,
                _: &str,
                _: &[String],
            ) -> Result<kvs3_common::s3::DeleteResult, kvs3_common::s3::StoreError> {
                Ok(kvs3_common::s3::DeleteResult {
                    status: 200,
                    deleted: vec![],
                    errors: vec![],
                })
            }
            async fn list(
                &self,
                _: &str,
                _: Option<&str>,
                _: Option<u32>,
                _: Option<&str>,
            ) -> Result<kvs3_common::s3::ListResult, kvs3_common::s3::StoreError> {
                if self.list_fail {
                    Err(kvs3_common::s3::StoreError::Http("list fail".into()))
                } else {
                    Ok(kvs3_common::s3::ListResult {
                        status: 200,
                        keys: vec![],
                        next_token: None,
                    })
                }
            }
        }
        let store = Arc::new(RecStore {
            head_status: 200,
            head_xxh3: "aa".into(),
            body: b"abc".to_vec(),
            gets: std::sync::atomic::AtomicUsize::new(0),
            heads: std::sync::atomic::AtomicUsize::new(0),
            list_fail: false,
        });
        let k1 = ck("k1");
        let state = Arc::new(KvcatState::new(cfg(1_000_000), Some(store.clone())));
        seed(&state, &[meta(&k1, "-", 100, "auto")]).await;
        let mut rep = kvs3_common::proto::ReportRequest::default();
        rep.corrupt.push(kvs3_common::proto::AbsentReport {
            key: k1.clone(),
            reason: "xxh3".into(),
        });
        state.report("n", &rep, 1000);
        assert_eq!(state.pending_verify.lock().unwrap().len(), 1);
        // gc_tick must not run verification inline.
        *state.mock_usage_override.lock().unwrap() = Some(0.1);
        let _ = gc_tick(&state, 1000).await;
        assert_eq!(state.pending_verify.lock().unwrap().len(), 1);
        assert_eq!(store.gets.load(Ordering::SeqCst), 0);
        // Matching HEAD metadata rejects the corrupt report without a GET.
        let (confirmed, rejected) = verify_pending_tombstones(&state, 2000).await;
        assert_eq!((confirmed, rejected), (0, 1));
        assert_eq!(store.gets.load(Ordering::SeqCst), 0);
        assert_eq!(store.heads.load(Ordering::SeqCst), 1);
        // Header mismatch falls back to GET and confirms a corrupted body.
        let store2 = Arc::new(RecStore {
            head_status: 200,
            head_xxh3: "ffffffffffffffff".into(),
            body: b"xyz".to_vec(),
            gets: std::sync::atomic::AtomicUsize::new(0),
            heads: std::sync::atomic::AtomicUsize::new(0),
            list_fail: false,
        });
        let state2 = Arc::new(KvcatState::new(cfg(1_000_000), Some(store2.clone())));
        seed(&state2, &[meta(&k1, "-", 100, "auto")]).await;
        state2.report("n", &rep, 1000);
        let (confirmed, rejected) = verify_pending_tombstones(&state2, 2000).await;
        assert_eq!((confirmed, rejected), (1, 0));
        assert_eq!(store2.gets.load(Ordering::SeqCst), 1);
        assert!(matches!(
            state2.namespaces.read().unwrap()["n"].objs[&k1].state,
            ObjState::Tomb { .. }
        ));
        // HEAD 404 confirms without GET.
        let store3 = Arc::new(RecStore {
            head_status: 404,
            head_xxh3: String::new(),
            body: vec![],
            gets: std::sync::atomic::AtomicUsize::new(0),
            heads: std::sync::atomic::AtomicUsize::new(0),
            list_fail: false,
        });
        let state3 = Arc::new(KvcatState::new(cfg(1_000_000), Some(store3.clone())));
        seed(&state3, &[meta(&k1, "-", 100, "auto")]).await;
        let mut rep_abs = kvs3_common::proto::ReportRequest::default();
        rep_abs.absent.push(kvs3_common::proto::AbsentReport {
            key: k1.clone(),
            reason: "404".into(),
        });
        state3.report("n", &rep_abs, 1000);
        let (confirmed, _) = verify_pending_tombstones(&state3, 2000).await;
        assert_eq!(confirmed, 1);
        assert_eq!(store3.gets.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn namespace_reclaim_respects_activity_and_meta() {
        let store = Arc::new(MemoryStore::new());
        let mut c = cfg(1000);
        c.ns_reclaim_idle_s = 1;
        let s = KvcatState::new(c, Some(store.clone()));
        s.ensure_ns("empty");
        {
            let mut map = s.namespaces.write().unwrap();
            map.get_mut("empty").unwrap().last_active_ms = 1000;
        }
        store.put_sync(
            "meta",
            &crate::snapshot::snap_key("kv", "empty"),
            b"snap".to_vec(),
            BTreeMap::new(),
        );
        store.put_sync(
            "meta",
            &crate::snapshot::state_key("kv", "empty"),
            b"state".to_vec(),
            BTreeMap::new(),
        );
        *s.mock_usage_override.lock().unwrap() = Some(0.1);
        let r = gc_tick(&s, 2000).await;
        assert_eq!(r.reclaimed_namespaces, 1);
        assert!(!s.namespaces.read().unwrap().contains_key("empty"));
        assert!(store
            .get_sync("meta", &crate::snapshot::snap_key("kv", "empty"))
            .is_none());
        assert!(store
            .get_sync("meta", &crate::snapshot::state_key("kv", "empty"))
            .is_none());
        assert_eq!(
            s.metrics.namespaces_reclaimed_total.load(Ordering::Relaxed),
            1
        );
        // Active instance prevents reclamation even when empty/idle.
        s.ensure_ns("busy");
        {
            let mut map = s.namespaces.write().unwrap();
            map.get_mut("busy").unwrap().last_active_ms = 1000;
        }
        let hb = kvs3_common::proto::HeartbeatRequest {
            ns: "busy".into(),
            ..Default::default()
        };
        s.heartbeat("inst", &hb, 2000);
        {
            let mut map = s.namespaces.write().unwrap();
            map.get_mut("busy").unwrap().last_active_ms = 1000;
        }
        let r2 = gc_tick(&s, 2500).await;
        assert_eq!(r2.reclaimed_namespaces, 0);
        assert!(s.namespaces.read().unwrap().contains_key("busy"));
        // Non-empty namespace is never reclaimed.
        s.ensure_ns("nonempty");
        {
            let mut map = s.namespaces.write().unwrap();
            let st = map.get_mut("nonempty").unwrap();
            st.last_active_ms = 1000;
            st.insert_present("x", &meta("x", "-", 4, "auto"), 1000, 1000);
        }
        let r3 = gc_tick(&s, 3000).await;
        assert_eq!(r3.reclaimed_namespaces, 0);
        assert!(s.namespaces.read().unwrap().contains_key("nonempty"));
    }

    #[tokio::test]
    async fn accounted_usage_source_uses_bucket_quota() {
        let store = Arc::new(MemoryStore::new());
        let mut c = cfg(0);
        c.usage_source = "accounted".into();
        c.bucket_quota_bytes = Some(1000);
        c.total_bytes = None;
        let s = KvcatState::new(c, Some(store));
        seed(
            &s,
            &[
                meta("a", "-", 300, "auto"),
                meta("b", "-", 300, "auto"),
                meta("c", "-", 300, "auto"),
            ],
        )
        .await;
        // 3 * 300 * 1.25 = 1125 physical accounted bytes / 1000 quota > hw.
        let r = gc_tick(&s, 1000).await;
        assert!(r.usage > s.cfg.hw, "usage={}", r.usage);
        // target = (1.125 - 0.75) * 1000 = 375 physical bytes == one 300-byte object (x1.25).
        assert_eq!(r.tombstoned, 1);
    }
    #[tokio::test]
    async fn due_purge_limited_per_tick() {
        let store = Arc::new(MemoryStore::new());
        let mut c = cfg(1_000_000);
        c.grace_s = 60;
        c.gc_max_purges_per_tick = 3;
        let s = KvcatState::new(c, Some(store.clone()));
        let mut objs = Vec::new();
        for i in 0..10u8 {
            let h = vec![i; 32];
            let kid = key_id(&h, 0).unwrap();
            let ok = object_key("n", &h, 0).unwrap();
            store.put_sync("kv", &ok, b"0123456789".to_vec(), BTreeMap::new());
            objs.push(meta(&kid, "-", 10, "auto"));
        }
        seed(&s, &objs).await;
        {
            let mut map = s.namespaces.write().unwrap();
            let st = map.get_mut("n").unwrap();
            for o in &objs {
                st.tombstone(&o.key, 1000);
            }
        }
        *s.mock_usage_override.lock().unwrap() = Some(0.1);
        let mut purged_total = 0u64;
        for tick in 0..4 {
            let r = gc_tick(&s, 100_000 + tick * 1000).await;
            let expect = if tick < 3 { 3 } else { 1 };
            assert_eq!(r.purged, expect, "tick {tick}");
            purged_total += r.purged;
        }
        assert_eq!(purged_total, 10);
        let map = s.namespaces.read().unwrap();
        let st = map.get("n").unwrap();
        assert_eq!(st.tombstone_count(), 0);
        assert!(st.due_index.is_empty());
        assert!(st.objs.is_empty());
    }

    struct PartialDeleteStore {
        inner: MemoryStore,
    }

    #[async_trait::async_trait]
    impl ObjectStore for PartialDeleteStore {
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
            meta: &BTreeMap<String, String>,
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
            keys: &[String],
        ) -> Result<kvs3_common::s3::DeleteResult, kvs3_common::s3::StoreError> {
            let mut deleted = Vec::new();
            let mut errors = Vec::new();
            for (i, k) in keys.iter().enumerate() {
                match i {
                    0 => {
                        deleted.push(k.clone());
                    }
                    1 => errors.push(kvs3_common::s3::DeleteError {
                        key: k.clone(),
                        code: "NoSuchKey".into(),
                    }),
                    2 => errors.push(kvs3_common::s3::DeleteError {
                        key: k.clone(),
                        code: "AccessDenied".into(),
                    }),
                    _ => {}
                }
            }
            Ok(kvs3_common::s3::DeleteResult {
                status: 200,
                deleted,
                errors,
            })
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

    struct FlakyDeleteStore {
        inner: MemoryStore,
        fail_keys: std::sync::Mutex<std::collections::HashSet<String>>,
        fail_batch: std::sync::atomic::AtomicBool,
    }

    #[async_trait::async_trait]
    impl ObjectStore for FlakyDeleteStore {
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
            meta: &BTreeMap<String, String>,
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
            if self.fail_batch.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(kvs3_common::s3::StoreError::Timeout(
                    "simulated delete timeout".into(),
                ));
            }
            let fails = self.fail_keys.lock().unwrap().clone();
            let mut deleted = Vec::new();
            let mut errors = Vec::new();
            let mut ok_keys = Vec::new();
            for k in keys {
                if fails.contains(k) {
                    errors.push(kvs3_common::s3::DeleteError {
                        key: k.clone(),
                        code: "AccessDenied".into(),
                    });
                } else {
                    deleted.push(k.clone());
                    ok_keys.push(k.clone());
                }
            }
            if !ok_keys.is_empty() {
                let _ = self.inner.delete_objects(bucket, &ok_keys).await;
            }
            Ok(kvs3_common::s3::DeleteResult {
                status: 200,
                deleted,
                errors,
            })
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

    fn simple_objs(keys: &[&str]) -> Vec<ObjMeta> {
        keys.iter().map(|k| meta(k, "-", 10, "auto")).collect()
    }

    fn tombstone_all(s: &KvcatState, objs: &[ObjMeta], now_ms: u64) {
        let mut map = s.namespaces.write().unwrap();
        let st = map.get_mut("n").unwrap();
        for o in objs {
            st.tombstone(&o.key, now_ms);
        }
    }

    #[tokio::test]
    async fn failed_delete_backoff_defers_retry_and_clears_on_success() {
        let store = Arc::new(FlakyDeleteStore {
            inner: MemoryStore::new(),
            fail_keys: std::sync::Mutex::new(std::collections::HashSet::new()),
            fail_batch: std::sync::atomic::AtomicBool::new(false),
        });
        let mut c = cfg(1_000_000);
        c.grace_s = 60;
        c.gc_max_purges_per_tick = 1;
        let s = KvcatState::new(c, Some(store.clone()));
        let k1 = ck("k1");
        let k2 = ck("k2");
        let k3 = ck("k3");
        let objs = vec![
            meta(&k1, "-", 10, "auto"),
            meta(&k2, "-", 10, "auto"),
            meta(&k3, "-", 10, "auto"),
        ];
        seed(&s, &objs).await;
        tombstone_all(&s, &objs, 1000);
        store.fail_keys.lock().unwrap().insert(ck_obj("k1"));
        *s.mock_usage_override.lock().unwrap() = Some(0.1);

        let next_at = 100_000 + crate::state::GC_RETRY_BASE_MS;
        let r = gc_tick(&s, 100_000).await;
        assert_eq!(r.due_backlog, 3);
        assert_eq!(r.delete_batches, 1);
        assert_eq!(r.purged, 0);
        assert_eq!(r.delete_errors, 1);
        assert_eq!(
            s.metrics.gc_delete_key_errors_total.load(Ordering::Relaxed),
            1
        );
        assert_eq!(
            s.metrics
                .gc_delete_batch_errors_total
                .load(Ordering::Relaxed),
            0
        );
        assert_eq!(s.metrics.gc_delete_errors_total.load(Ordering::Relaxed), 1);
        {
            let map = s.namespaces.read().unwrap();
            let st = map.get("n").unwrap();
            assert_eq!(st.due_index.len(), 3);
            assert!(st.due_index.contains(&(next_at, k1.clone())));
            match st.objs[&k1].state {
                ObjState::Tomb { at_ms } => assert_eq!(at_ms, next_at),
                _ => panic!("expected tomb"),
            }
            assert_eq!(st.gc_retry[&k1].failures, 1);
            assert!(st.gc_retry_due.contains(&(next_at, k1.clone())));
        }
        let r = gc_tick(&s, 101_000).await;
        assert_eq!(r.purged, 1);
        assert_eq!(r.delete_errors, 0);
        assert!(!s.namespaces.read().unwrap()["n"].objs.contains_key(&k2));
        assert!(s.namespaces.read().unwrap()["n"].objs.contains_key(&k1));
        let r = gc_tick(&s, 102_000).await;
        assert_eq!(r.purged, 1);
        assert!(s.namespaces.read().unwrap()["n"].objs.contains_key(&k1));
        let r = gc_tick(&s, next_at - 1).await;
        assert_eq!(r.delete_batches, 0);
        assert_eq!(r.due_backlog, 0);
        let r = gc_tick(&s, next_at).await;
        assert_eq!(r.delete_errors, 1);
        let second_at = next_at + 10_000;
        {
            let map = s.namespaces.read().unwrap();
            let st = map.get("n").unwrap();
            match st.objs[&k1].state {
                ObjState::Tomb { at_ms } => assert_eq!(at_ms, second_at),
                _ => panic!("expected tomb"),
            }
            assert_eq!(st.gc_retry[&k1].failures, 2);
            assert!(st.gc_retry_due.contains(&(second_at, k1.clone())));
        }
        store.fail_keys.lock().unwrap().clear();
        let r = gc_tick(&s, second_at).await;
        assert_eq!(r.purged, 1);
        assert_eq!(r.delete_errors, 0);
        let map = s.namespaces.read().unwrap();
        let st = map.get("n").unwrap();
        assert!(st.objs.is_empty());
        assert!(st.due_index.is_empty());
        assert!(st.gc_retry.is_empty());
        assert!(st.gc_retry_due.is_empty());
        assert_eq!(s.metrics.gc_purged_total.load(Ordering::Relaxed), 3);
        assert!(s.metrics.gc_delete_seconds.count() >= 5);
    }

    #[tokio::test]
    async fn repeated_delete_failures_poison_and_republish_recovers() {
        let store = Arc::new(FlakyDeleteStore {
            inner: MemoryStore::new(),
            fail_keys: std::sync::Mutex::new(std::collections::HashSet::new()),
            fail_batch: std::sync::atomic::AtomicBool::new(false),
        });
        let mut c = cfg(1_000_000);
        c.grace_s = 60;
        c.gc_max_purges_per_tick = 1;
        let s = KvcatState::new(c, Some(store.clone()));
        let k1 = ck("k1");
        let objs = vec![meta(&k1, "-", 10, "auto")];
        seed(&s, &objs).await;
        tombstone_all(&s, &objs, 1000);
        store.fail_keys.lock().unwrap().insert(ck_obj("k1"));
        *s.mock_usage_override.lock().unwrap() = Some(0.1);

        let mut now = 100_000u64;
        let mut last_poisoned = 0u64;
        for attempt in 1..=crate::state::GC_RETRY_MAX_FAILURES {
            let r = gc_tick(&s, now).await;
            last_poisoned = r.poisoned;
            assert_eq!(r.delete_errors, 1, "attempt {attempt}");
            let map = s.namespaces.read().unwrap();
            let st = map.get("n").unwrap();
            if attempt < crate::state::GC_RETRY_MAX_FAILURES {
                let expected = now + crate::state::gc_retry_delay_ms(attempt);
                match st.objs[&k1].state {
                    ObjState::Tomb { at_ms } => assert_eq!(at_ms, expected),
                    _ => panic!("expected tomb"),
                }
                assert!(st.due_index.contains(&(expected, k1.clone())));
                assert_eq!(st.gc_retry[&k1].failures, attempt);
                assert!(st.gc_retry_due.contains(&(expected, k1.clone())));
                drop(map);
                now = expected;
            } else {
                assert_eq!(st.gc_retry[&k1].failures, 10);
                assert!(!st.due_index.iter().any(|(_, k)| k == &k1));
                assert!(st.gc_retry_due.is_empty());
            }
        }
        assert_eq!(last_poisoned, 1);
        assert_eq!(s.metrics.gc_poisoned_total.load(Ordering::Relaxed), 1);
        let r = gc_tick(&s, 10_000_000).await;
        assert_eq!(r.delete_batches, 0);
        assert_eq!(r.purged, 0);
        assert_eq!(r.delete_errors, 0);
        assert_eq!(r.due_backlog, 0);
        assert!(s.namespaces.read().unwrap()["n"].objs.contains_key(&k1));
        let mut rep = kvs3_common::proto::ReportRequest::default();
        rep.access.push(k1.clone());
        s.report("n", &rep, 10_000_001);
        assert!(s.namespaces.read().unwrap()["n"].due_index.is_empty());
        let mut m = meta(&k1, "-", 10, "auto");
        m.xxh3 = "bb".into();
        let (p, skipped) = s.publish("n", "i", &[m], 10_000_002);
        assert_eq!((p, skipped), (1, 0));
        let map = s.namespaces.read().unwrap();
        let st = map.get("n").unwrap();
        assert!(st.gc_retry.is_empty());
        assert!(st.gc_retry_due.is_empty());
        assert_eq!(st.tombstone_count(), 0);
        assert_eq!(st.present_count(), 1);
    }

    #[tokio::test]
    async fn batch_delete_timeout_backs_off_all_keys() {
        let store = Arc::new(FlakyDeleteStore {
            inner: MemoryStore::new(),
            fail_keys: std::sync::Mutex::new(std::collections::HashSet::new()),
            fail_batch: std::sync::atomic::AtomicBool::new(true),
        });
        let mut c = cfg(1_000_000);
        c.grace_s = 60;
        let s = KvcatState::new(c, Some(store.clone()));
        let k1 = ck("k1");
        let k2 = ck("k2");
        let objs = vec![meta(&k1, "-", 10, "auto"), meta(&k2, "-", 10, "auto")];
        seed(&s, &objs).await;
        tombstone_all(&s, &objs, 1000);
        *s.mock_usage_override.lock().unwrap() = Some(0.1);

        let r = gc_tick(&s, 100_000).await;
        assert_eq!(r.delete_batches, 1);
        assert_eq!(r.purged, 0);
        assert_eq!(r.delete_errors, 1);
        assert_eq!(
            s.metrics
                .gc_delete_batch_errors_total
                .load(Ordering::Relaxed),
            1
        );
        assert_eq!(
            s.metrics.gc_delete_key_errors_total.load(Ordering::Relaxed),
            0
        );
        assert_eq!(s.metrics.gc_delete_errors_total.load(Ordering::Relaxed), 1);
        let at = 100_000 + crate::state::GC_RETRY_BASE_MS;
        {
            let map = s.namespaces.read().unwrap();
            let st = map.get("n").unwrap();
            for k in [&k1, &k2] {
                match st.objs[k].state {
                    ObjState::Tomb { at_ms } => assert_eq!(at_ms, at),
                    _ => panic!("expected tomb"),
                }
                assert!(st.due_index.contains(&(at, k.clone())));
                assert_eq!(st.gc_retry[k].failures, 1);
            }
        }
        store
            .fail_batch
            .store(false, std::sync::atomic::Ordering::SeqCst);
        let r = gc_tick(&s, at).await;
        assert_eq!(r.delete_batches, 1);
        assert_eq!(r.purged, 2);
        assert_eq!(r.delete_errors, 0);
        let map = s.namespaces.read().unwrap();
        let st = map.get("n").unwrap();
        assert!(st.objs.is_empty());
        assert!(st.due_index.is_empty());
        assert!(st.gc_retry.is_empty());
        assert!(st.gc_retry_due.is_empty());
        assert_eq!(s.metrics.gc_purged_total.load(Ordering::Relaxed), 2);
    }

    #[tokio::test]
    async fn delete_error_map_does_not_panic_and_retries() {
        let store = Arc::new(PartialDeleteStore {
            inner: MemoryStore::new(),
        });
        let mut c = cfg(1_000_000);
        c.grace_s = 60;
        let s = KvcatState::new(c, Some(store.clone()));
        let mut objs = Vec::new();
        for i in 0..5u8 {
            let h = vec![i; 32];
            let kid = key_id(&h, 0).unwrap();
            let ok = object_key("n", &h, 0).unwrap();
            store
                .inner
                .put_sync("kv", &ok, b"0123456789".to_vec(), BTreeMap::new());
            objs.push(meta(&kid, "-", 10, "auto"));
        }
        seed(&s, &objs).await;
        {
            let mut map = s.namespaces.write().unwrap();
            let st = map.get_mut("n").unwrap();
            for o in &objs {
                st.tombstone(&o.key, 1000);
            }
        }
        *s.mock_usage_override.lock().unwrap() = Some(0.1);
        let r = gc_tick(&s, 100_000).await;
        // keys[0] deleted, keys[1] NoSuchKey -> purged; keys[2] AccessDenied
        // and keys[3..] omitted -> errors, kept for retry.
        assert_eq!(r.purged, 2);
        assert_eq!(r.delete_errors, 3);
        let map = s.namespaces.read().unwrap();
        let st = map.get("n").unwrap();
        assert_eq!(st.tombstone_count(), 3);
        assert_eq!(st.due_index.len(), 3, "failed deletes re-enter due_index");
    }

    struct DelayedStore {
        inner: MemoryStore,
        delay_ms: u64,
        in_flight: std::sync::atomic::AtomicUsize,
        max_in_flight: std::sync::atomic::AtomicUsize,
        calls: std::sync::atomic::AtomicUsize,
        fail_keys: std::sync::Mutex<std::collections::HashSet<String>>,
        fail_batch: std::sync::atomic::AtomicBool,
    }

    impl DelayedStore {
        fn new(delay_ms: u64) -> Self {
            Self {
                inner: MemoryStore::new(),
                delay_ms,
                in_flight: std::sync::atomic::AtomicUsize::new(0),
                max_in_flight: std::sync::atomic::AtomicUsize::new(0),
                calls: std::sync::atomic::AtomicUsize::new(0),
                fail_keys: std::sync::Mutex::new(std::collections::HashSet::new()),
                fail_batch: std::sync::atomic::AtomicBool::new(false),
            }
        }
    }

    #[async_trait::async_trait]
    impl ObjectStore for DelayedStore {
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
            meta: &BTreeMap<String, String>,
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
            let cur = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_in_flight.fetch_max(cur, Ordering::SeqCst);
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
            }
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            if self.fail_batch.load(Ordering::SeqCst) {
                return Err(kvs3_common::s3::StoreError::Timeout(
                    "simulated concurrent batch timeout".into(),
                ));
            }
            let fails = self.fail_keys.lock().unwrap().clone();
            let mut deleted = Vec::new();
            let mut errors = Vec::new();
            let mut ok_keys = Vec::new();
            for k in keys {
                if fails.contains(k) {
                    errors.push(kvs3_common::s3::DeleteError {
                        key: k.clone(),
                        code: "AccessDenied".into(),
                    });
                } else {
                    deleted.push(k.clone());
                    ok_keys.push(k.clone());
                }
            }
            if !ok_keys.is_empty() {
                let _ = self.inner.delete_objects(bucket, &ok_keys).await;
            }
            Ok(kvs3_common::s3::DeleteResult {
                status: 200,
                deleted,
                errors,
            })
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

    fn numbered_objs(n: usize) -> Vec<ObjMeta> {
        (0..n)
            .map(|i| meta(&ck(&format!("k{i:04}")), "-", 10, "auto"))
            .collect()
    }

    #[tokio::test]
    async fn concurrent_delete_batches_overlap_partial_fail_and_retry() {
        let store = Arc::new(DelayedStore::new(30));
        let mut c = cfg(1_000_000);
        c.grace_s = 60;
        c.gc_max_purges_per_tick = 1000;
        c.gc_delete_concurrency = 4;
        c.gc_delete_batch_keys = 100;
        let s = KvcatState::new(c, Some(store.clone()));
        let objs = numbered_objs(450);
        seed(&s, &objs).await;
        tombstone_all(&s, &objs, 1000);
        let fk7 = ck("k0007");
        let fk333 = ck("k0333");
        store.fail_keys.lock().unwrap().insert(ck_obj("k0007"));
        store.fail_keys.lock().unwrap().insert(ck_obj("k0333"));
        *s.mock_usage_override.lock().unwrap() = Some(0.1);

        let r = gc_tick(&s, 100_000).await;
        assert_eq!(r.due_backlog, 450);
        assert_eq!(r.delete_batches, 5);
        assert_eq!(r.purged, 448);
        assert_eq!(r.delete_errors, 2);
        let peak = store.max_in_flight.load(Ordering::SeqCst);
        assert!(peak > 1, "batches should overlap, peak={peak}");
        assert!(peak <= 4, "peak={peak} exceeds concurrency");
        assert_eq!(store.calls.load(Ordering::SeqCst), 5);
        assert_eq!(store.in_flight.load(Ordering::SeqCst), 0);
        assert_eq!(s.metrics.gc_delete_batches_total.load(Ordering::Relaxed), 5);
        assert_eq!(
            s.metrics.gc_delete_key_errors_total.load(Ordering::Relaxed),
            2
        );
        assert_eq!(
            s.metrics
                .gc_delete_batch_errors_total
                .load(Ordering::Relaxed),
            0
        );
        assert_eq!(s.metrics.gc_delete_errors_total.load(Ordering::Relaxed), 2);
        assert_eq!(s.metrics.delete_objects_total.load(Ordering::Relaxed), 448);
        let next_at = 100_000 + crate::state::GC_RETRY_BASE_MS;
        {
            let map = s.namespaces.read().unwrap();
            let st = map.get("n").unwrap();
            assert_eq!(st.tombstone_count(), 2);
            assert_eq!(st.due_index.len(), 2);
            for k in [&fk7, &fk333] {
                assert!(st.objs.contains_key(k));
                match st.objs[k].state {
                    ObjState::Tomb { at_ms } => assert_eq!(at_ms, next_at),
                    _ => panic!("expected tomb"),
                }
                assert!(st.due_index.contains(&(next_at, k.clone())));
                assert_eq!(st.gc_retry[k].failures, 1);
            }
        }
        // Failed keys retry at their backoff deadline while the store is healthy.
        store.fail_keys.lock().unwrap().clear();
        let r2 = gc_tick(&s, next_at).await;
        assert_eq!(r2.due_backlog, 2);
        assert_eq!(r2.delete_batches, 1);
        assert_eq!(r2.purged, 2);
        assert_eq!(r2.delete_errors, 0);
        let map = s.namespaces.read().unwrap();
        let st = map.get("n").unwrap();
        assert!(st.objs.is_empty());
        assert!(st.due_index.is_empty());
        assert!(st.gc_retry.is_empty());
        assert!(st.gc_retry_due.is_empty());
        assert_eq!(s.metrics.gc_purged_total.load(Ordering::Relaxed), 450);
    }

    #[tokio::test]
    async fn delete_concurrency_one_matches_serial_behavior() {
        let store = Arc::new(DelayedStore::new(10));
        let mut c = cfg(1_000_000);
        c.grace_s = 60;
        c.gc_max_purges_per_tick = 1000;
        c.gc_delete_concurrency = 1;
        c.gc_delete_batch_keys = 100;
        let s = KvcatState::new(c, Some(store.clone()));
        let objs = numbered_objs(150);
        seed(&s, &objs).await;
        tombstone_all(&s, &objs, 1000);
        *s.mock_usage_override.lock().unwrap() = Some(0.1);

        let r = gc_tick(&s, 100_000).await;
        assert_eq!(r.delete_batches, 2);
        assert_eq!(r.purged, 150);
        assert_eq!(r.delete_errors, 0);
        assert_eq!(store.max_in_flight.load(Ordering::SeqCst), 1);
        assert_eq!(store.calls.load(Ordering::SeqCst), 2);
        assert!(s.namespaces.read().unwrap()["n"].objs.is_empty());
    }

    #[tokio::test]
    async fn concurrent_batch_errors_back_off_all_keys() {
        let store = Arc::new(DelayedStore::new(20));
        store.fail_batch.store(true, Ordering::SeqCst);
        let mut c = cfg(1_000_000);
        c.grace_s = 60;
        c.gc_max_purges_per_tick = 1000;
        c.gc_delete_concurrency = 4;
        c.gc_delete_batch_keys = 100;
        let s = KvcatState::new(c, Some(store.clone()));
        let objs = numbered_objs(250);
        seed(&s, &objs).await;
        tombstone_all(&s, &objs, 1000);
        *s.mock_usage_override.lock().unwrap() = Some(0.1);

        let r = gc_tick(&s, 100_000).await;
        assert_eq!(r.delete_batches, 3);
        assert_eq!(r.purged, 0);
        assert_eq!(r.delete_errors, 3);
        assert_eq!(
            s.metrics
                .gc_delete_batch_errors_total
                .load(Ordering::Relaxed),
            3
        );
        assert_eq!(
            s.metrics.gc_delete_key_errors_total.load(Ordering::Relaxed),
            0
        );
        let peak = store.max_in_flight.load(Ordering::SeqCst);
        assert!(peak > 1, "batches should overlap, peak={peak}");
        assert!(peak <= 4, "peak={peak} exceeds concurrency");
        let next_at = 100_000 + crate::state::GC_RETRY_BASE_MS;
        {
            let map = s.namespaces.read().unwrap();
            let st = map.get("n").unwrap();
            assert_eq!(st.tombstone_count(), 250);
            assert_eq!(st.due_index.len(), 250);
            for (at, k) in st.due_index.iter() {
                assert_eq!(*at, next_at);
                assert_eq!(st.gc_retry[k].failures, 1);
            }
        }
        // Retry once the store recovers: all three batches delete successfully.
        store.fail_batch.store(false, Ordering::SeqCst);
        let r2 = gc_tick(&s, next_at).await;
        assert_eq!(r2.delete_batches, 3);
        assert_eq!(r2.purged, 250);
        assert_eq!(r2.delete_errors, 0);
        let map = s.namespaces.read().unwrap();
        let st = map.get("n").unwrap();
        assert!(st.objs.is_empty());
        assert!(st.due_index.is_empty());
        assert!(st.gc_retry.is_empty());
        assert!(st.gc_retry_due.is_empty());
    }

    fn temp_meta(key: &str, parent: &str, len: u32, class: &str) -> ObjMeta {
        let mut m = meta(key, parent, len, class);
        m.durability = "temp".into();
        m
    }

    #[tokio::test]
    async fn temp_ttl_grace_bucket_and_durable_unaffected() {
        let store = Arc::new(MemoryStore::new());
        let mut c = cfg(1_000_000);
        c.s3_bucket = "kv".into();
        c.temp_bucket = Some("kv-temp".into());
        c.temp_ttl_s = 5;
        c.temp_grace_s = 2;
        c.grace_s = 60;
        let state = KvcatState::new(c, Some(store.clone()));
        let h1 = vec![1u8; 32];
        let h2 = vec![2u8; 32];
        let kt = key_id(&h1, 0).unwrap();
        let kd = key_id(&h2, 0).unwrap();
        let obj_t = object_key("n", &h1, 0).unwrap();
        let obj_d = object_key("n", &h2, 0).unwrap();
        store.put_sync("kv-temp", &obj_t, b"tempdata".to_vec(), BTreeMap::new());
        store.put_sync("kv", &obj_d, b"duradata".to_vec(), BTreeMap::new());
        state.claim("n", "i", 60, &[kt.clone(), kd.clone()], 0);
        state.publish(
            "n",
            "i",
            &[temp_meta(&kt, "-", 10, "auto"), meta(&kd, "-", 10, "auto")],
            1000,
        );
        *state.mock_usage_override.lock().unwrap() = Some(0.1);
        // Before TTL: nothing expires, durable is unaffected by temp TTL.
        let r = gc_tick(&state, 5000).await;
        assert_eq!(r.tombstoned, 0);
        assert!(matches!(
            state.namespaces.read().unwrap()["n"].objs[&kt].state,
            ObjState::Present
        ));
        assert!(matches!(
            state.namespaces.read().unwrap()["n"].objs[&kd].state,
            ObjState::Present
        ));
        // At now=7000, t_store=1000 <= 7000-5000 -> temp expires only.
        let r = gc_tick(&state, 7000).await;
        assert_eq!(r.tombstoned, 1);
        assert_eq!(r.purged, 0);
        {
            let map = state.namespaces.read().unwrap();
            let st = map.get("n").unwrap();
            assert!(matches!(st.objs[&kt].state, ObjState::Tomb { .. }));
            assert!(matches!(st.objs[&kd].state, ObjState::Present));
            assert!(st.temp_index.is_empty());
            assert!(st.temp_due_index.contains(&(7000, kt.clone())));
            assert_eq!(st.log.back().unwrap().removes, vec![kt.clone()]);
        }
        // Temp grace is 2s (not durable 60s): not purged at 1.5s.
        let r = gc_tick(&state, 8500).await;
        assert_eq!(r.purged, 0);
        assert!(store.get_sync("kv-temp", &obj_t).is_some());
        // Purged after temp grace from the temp bucket only.
        let r = gc_tick(&state, 9000).await;
        assert_eq!(r.purged, 1);
        assert!(store.get_sync("kv-temp", &obj_t).is_none());
        assert!(store.get_sync("kv", &obj_d).is_some());
        {
            let map = state.namespaces.read().unwrap();
            let st = map.get("n").unwrap();
            assert!(!st.objs.contains_key(&kt));
            assert!(st.objs.contains_key(&kd));
        }
        // Durable tombstone still uses grace_s (60s), not temp_grace_s.
        state
            .namespaces
            .write()
            .unwrap()
            .get_mut("n")
            .unwrap()
            .tombstone(&kd, 9000);
        let r = gc_tick(&state, 68_000).await;
        assert_eq!(r.purged, 0);
        assert!(store.get_sync("kv", &obj_d).is_some());
        let r = gc_tick(&state, 69_000).await;
        assert_eq!(r.purged, 1);
        assert!(store.get_sync("kv", &obj_d).is_none());
    }

    #[tokio::test]
    async fn temp_ttl_without_temp_bucket_deletes_from_main_bucket() {
        let store = Arc::new(MemoryStore::new());
        let mut c = cfg(1_000_000);
        c.temp_bucket = None;
        c.temp_ttl_s = 1;
        c.temp_grace_s = 0;
        let state = KvcatState::new(c, Some(store.clone()));
        let h = vec![7u8; 32];
        let k = key_id(&h, 0).unwrap();
        let obj = object_key("n", &h, 0).unwrap();
        store.put_sync("kv", &obj, b"temp".to_vec(), BTreeMap::new());
        state.claim("n", "i", 60, std::slice::from_ref(&k), 0);
        state.publish("n", "i", &[temp_meta(&k, "-", 10, "auto")], 1000);
        *state.mock_usage_override.lock().unwrap() = Some(0.1);
        // TTL expired and temp_grace=0 => tombstone and purge in one tick.
        let r = gc_tick(&state, 2000).await;
        assert_eq!(r.tombstoned, 1);
        assert_eq!(r.purged, 1);
        assert!(store.get_sync("kv", &obj).is_none());
        assert!(state.namespaces.read().unwrap()["n"].objs.is_empty());
    }

    #[tokio::test]
    async fn mixed_durability_due_purge_groups_delete_batches_by_bucket() {
        let store = Arc::new(MemoryStore::new());
        let mut c = cfg(1_000_000);
        c.temp_bucket = Some("kv-temp".into());
        c.temp_ttl_s = 0;
        c.temp_grace_s = 0;
        c.grace_s = 0;
        let state = KvcatState::new(c, Some(store.clone()));
        let h1 = vec![11u8; 32];
        let h2 = vec![12u8; 32];
        let kt = key_id(&h1, 0).unwrap();
        let kd = key_id(&h2, 0).unwrap();
        let obj_t = object_key("n", &h1, 0).unwrap();
        let obj_d = object_key("n", &h2, 0).unwrap();
        store.put_sync("kv-temp", &obj_t, b"t".to_vec(), BTreeMap::new());
        store.put_sync("kv", &obj_d, b"d".to_vec(), BTreeMap::new());
        state.claim("n", "i", 60, &[kt.clone(), kd.clone()], 0);
        state.publish(
            "n",
            "i",
            &[temp_meta(&kt, "-", 10, "auto"), meta(&kd, "-", 10, "auto")],
            1000,
        );
        {
            let mut map = state.namespaces.write().unwrap();
            let st = map.get_mut("n").unwrap();
            st.tombstone(&kt, 2000);
            st.tombstone(&kd, 2000);
        }
        *state.mock_usage_override.lock().unwrap() = Some(0.1);
        let r = gc_tick(&state, 2000).await;
        assert_eq!(r.purged, 2);
        assert_eq!(r.delete_batches, 2);
        assert_eq!(r.delete_errors, 0);
        assert!(store.get_sync("kv-temp", &obj_t).is_none());
        assert!(store.get_sync("kv", &obj_d).is_none());
        assert!(state.namespaces.read().unwrap()["n"].objs.is_empty());
    }

    #[tokio::test]
    async fn verify_pending_tombstones_selects_bucket_by_durability() {
        let store = Arc::new(MemoryStore::new());
        let mut c = cfg(1_000_000);
        c.temp_bucket = Some("kv-temp".into());
        let state = KvcatState::new(c, Some(store.clone()));
        let h = vec![21u8; 32];
        let k = key_id(&h, 0).unwrap();
        let obj = object_key("n", &h, 0).unwrap();
        let body = b"abc".to_vec();
        let xxh = xxh3_hex(&body);
        store.put_sync(
            "kv-temp",
            &obj,
            body.clone(),
            BTreeMap::from([("kv-xxh3".to_string(), xxh.clone())]),
        );
        let mut m = temp_meta(&k, "-", body.len() as u32, "auto");
        m.xxh3 = xxh;
        state.claim("n", "i", 60, std::slice::from_ref(&k), 0);
        state.publish("n", "i", &[m], 1000);
        let mut rep = kvs3_common::proto::ReportRequest::default();
        rep.corrupt.push(kvs3_common::proto::AbsentReport {
            key: k.clone(),
            reason: "xxh3".into(),
        });
        state.report("n", &rep, 1000);
        let (confirmed, rejected) = verify_pending_tombstones(&state, 2000).await;
        // HEAD must hit the temp bucket and see the valid object -> rejected.
        assert_eq!((confirmed, rejected), (0, 1));
        assert!(matches!(
            state.namespaces.read().unwrap()["n"].objs[&k].state,
            ObjState::Present
        ));
    }

    struct RecordingStore {
        inner: MemoryStore,
        delete_calls: std::sync::Mutex<Vec<(String, Vec<String>)>>,
    }

    #[async_trait::async_trait]
    impl ObjectStore for RecordingStore {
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
            meta: &BTreeMap<String, String>,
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
            self.delete_calls
                .lock()
                .unwrap()
                .push((bucket.to_string(), keys.to_vec()));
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

    fn seg_meta(key: &str, seg: &str, off: u32, mac: &str) -> ObjMeta {
        let mut m = meta(key, "-", 4, "auto");
        m.seg = seg.to_string();
        m.seg_off = off;
        m.mac = mac.to_string();
        m
    }

    #[tokio::test]
    async fn segment_gc_keeps_referenced_segment_until_last_ref_and_dedupes() {
        let store = Arc::new(RecordingStore {
            inner: MemoryStore::new(),
            delete_calls: std::sync::Mutex::new(Vec::new()),
        });
        let mut c = cfg(1_000_000);
        c.grace_s = 0;
        c.temp_ttl_s = 0;
        c.temp_grace_s = 0;
        c.temp_bucket = Some("kv-temp".into());
        let state = KvcatState::new(c, Some(store.clone()));
        let seg1 = "seg/n/aa/bb/1000-i0000000000000000-job-0.seg";
        let seg2 = "seg/n/aa/bb/1001-i0000000000000000-job-1.seg";
        let seg3 = "seg/n/aa/bb/1002-i0000000000000000-job-2.seg";
        store
            .inner
            .put_sync("kv", seg1, b"seg1".to_vec(), BTreeMap::new());
        store
            .inner
            .put_sync("kv-temp", seg2, b"seg2".to_vec(), BTreeMap::new());
        store
            .inner
            .put_sync("kv", seg3, b"seg3".to_vec(), BTreeMap::new());
        let m1 = seg_meta("k1", seg1, 0, "m1");
        let m2 = seg_meta("k2", seg1, 4, "m2");
        let mut m3 = seg_meta("k3", seg2, 0, "m3");
        m3.durability = "temp".into();
        state.publish("n", "i", &[m1.clone(), m2.clone(), m3.clone()], 1000);
        assert_eq!(state.namespaces.read().unwrap()["n"].seg_ref_count(seg1), 2);
        *state.mock_usage_override.lock().unwrap() = Some(0.1);
        // Tombstone k1: k2 still Present -> segment kept, chunk metadata purged.
        {
            let mut map = state.namespaces.write().unwrap();
            let st = map.get_mut("n").unwrap();
            st.tombstone("k1", 2000);
        }
        let r = gc_tick(&state, 2000).await;
        assert_eq!(r.purged, 1);
        assert!(store.delete_calls.lock().unwrap().is_empty());
        assert!(store.inner.get_sync("kv", seg1).is_some());
        {
            let map = state.namespaces.read().unwrap();
            let st = map.get("n").unwrap();
            assert!(!st.objs.contains_key("k1"));
            assert_eq!(st.seg_ref_count(seg1), 1);
            assert!(matches!(st.objs["k2"].state, ObjState::Present));
        }
        // Last refs: k2 (kv seg1) and k3 (kv-temp seg2) purge from their buckets.
        {
            let mut map = state.namespaces.write().unwrap();
            let st = map.get_mut("n").unwrap();
            st.tombstone("k2", 3000);
            st.tombstone("k3", 3000);
        }
        let r = gc_tick(&state, 3000).await;
        assert_eq!(r.purged, 2);
        assert_eq!(r.delete_errors, 0);
        {
            let calls = store.delete_calls.lock().unwrap();
            assert_eq!(calls.len(), 2);
            let kv: Vec<&(String, Vec<String>)> = calls.iter().filter(|(b, _)| b == "kv").collect();
            let t: Vec<&(String, Vec<String>)> =
                calls.iter().filter(|(b, _)| b == "kv-temp").collect();
            assert_eq!(kv.len(), 1);
            assert_eq!(kv[0].1, vec![seg1.to_string()]);
            assert_eq!(t.len(), 1);
            assert_eq!(t[0].1, vec![seg2.to_string()]);
        }
        assert!(store.inner.get_sync("kv", seg1).is_none());
        assert!(store.inner.get_sync("kv-temp", seg2).is_none());
        // Two chunks sharing a segment both purged in one tick delete it once.
        let m4 = seg_meta("k4", seg3, 0, "m4");
        let m5 = seg_meta("k5", seg3, 4, "m5");
        state.publish("n", "i", &[m4, m5], 4000);
        {
            let mut map = state.namespaces.write().unwrap();
            let st = map.get_mut("n").unwrap();
            st.tombstone("k4", 5000);
            st.tombstone("k5", 5000);
        }
        store.delete_calls.lock().unwrap().clear();
        let r = gc_tick(&state, 5000).await;
        assert_eq!(r.purged, 2);
        {
            let calls = store.delete_calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].1, vec![seg3.to_string()]);
        }
        assert!(store.inner.get_sync("kv", seg3).is_none());
        assert!(state.namespaces.read().unwrap()["n"].objs.is_empty());
    }

    #[tokio::test]
    async fn segment_delete_failure_backoff_retries_and_verify_confirms_segment_chunks() {
        let store = Arc::new(FlakyDeleteStore {
            inner: MemoryStore::new(),
            fail_keys: std::sync::Mutex::new(std::collections::HashSet::new()),
            fail_batch: std::sync::atomic::AtomicBool::new(false),
        });
        let mut c = cfg(1_000_000);
        c.grace_s = 0;
        let state = KvcatState::new(c, Some(store.clone()));
        let seg = "seg/n/aa/bb/1000-i0000000000000000-job-0.seg";
        store
            .inner
            .put_sync("kv", seg, b"seg".to_vec(), BTreeMap::new());
        let k1 = ck("k1");
        let m = seg_meta(&k1, seg, 0, "m1");
        state.publish("n", "i", &[m], 1000);
        // Absent/corrupt report: legacy key is missing (404) -> confirmed.
        let mut rep = kvs3_common::proto::ReportRequest::default();
        rep.absent.push(kvs3_common::proto::AbsentReport {
            key: k1.clone(),
            reason: "404".into(),
        });
        state.report("n", &rep, 1500);
        let (confirmed, rejected) = verify_pending_tombstones(&state, 2000).await;
        assert_eq!((confirmed, rejected), (1, 0));
        assert!(matches!(
            state.namespaces.read().unwrap()["n"].objs[&k1].state,
            ObjState::Tomb { .. }
        ));
        // Fail the segment delete: backoff, segment stays, tombstone retained.
        store.fail_keys.lock().unwrap().insert(seg.to_string());
        *state.mock_usage_override.lock().unwrap() = Some(0.1);
        let r = gc_tick(&state, 2000).await;
        assert_eq!(r.purged, 0);
        assert_eq!(r.delete_errors, 1);
        assert!(store.inner.get_sync("kv", seg).is_some());
        assert!(state.namespaces.read().unwrap()["n"].objs.contains_key(&k1));
        // Clear failure and retry at backoff time -> segment deleted once.
        store.fail_keys.lock().unwrap().clear();
        let retry_at = 2000 + crate::state::GC_RETRY_BASE_MS;
        let r = gc_tick(&state, retry_at).await;
        assert_eq!(r.purged, 1);
        assert_eq!(r.delete_errors, 0);
        assert!(store.inner.get_sync("kv", seg).is_none());
        assert!(state.namespaces.read().unwrap()["n"].objs.is_empty());
    }
}
