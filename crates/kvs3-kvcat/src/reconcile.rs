use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::Ordering;
use std::time::Instant;

use kvs3_common::key::{
    deletable_row_key, deletable_seg_key, key_id, parse_object_key, parse_segment_object_key,
    seg_prefix,
};
use kvs3_common::proto::ObjMeta;
use kvs3_common::s3::GetObject;

use crate::deleter::{delete_checked, KeyOutcome};
use crate::state::{Durability, KvcatState, ObjState};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    pub scanned: u64,
    pub adopted: u64,
    pub isolated: u64,
    pub deleted: u64,
    /// Segment objects scanned during the orphan-segment sweep.
    pub seg_scanned: u64,
    /// Unreferenced segment objects older than the 1h grace deleted.
    pub seg_deleted: u64,
}

fn hdr<'a>(obj: &'a GetObject, name: &str) -> Option<&'a str> {
    obj.headers
        .get(&format!("x-amz-meta-{name}"))
        .map(|s| s.as_str())
}

pub(crate) fn key_id_from_object_key(object_key: &str) -> Option<String> {
    let (_ns, hash, group) = parse_object_key(object_key).ok()?;
    Some(format!("{}-g{}", hex::encode(&hash), group))
}

pub(crate) fn parse_adopt_meta(ns: &str, object_key: &str, head: &GetObject) -> Option<ObjMeta> {
    let (ns2, hash, group) = parse_object_key(object_key).ok()?;
    if ns2 != ns {
        return None;
    }
    let expected_k = key_id(&hash, group).ok()?;
    let meta_ns = hdr(head, "kv-ns")?;
    if meta_ns != ns {
        return None;
    }
    let meta_key = hdr(head, "kv-key")?;
    if meta_key != expected_k {
        return None;
    }
    let xxh3 = hdr(head, "kv-xxh3")?;
    if xxh3.is_empty() {
        return None;
    }
    let len: u32 = hdr(head, "kv-len")?.parse().ok()?;
    let pos: u32 = hdr(head, "kv-pos")?.parse().ok()?;
    let parent = hdr(head, "kv-parent").unwrap_or("-").to_string();
    let class = hdr(head, "kv-class").unwrap_or("auto").to_string();
    let durability = hdr(head, "kv-durability").unwrap_or("").to_string();
    Some(ObjMeta {
        key: expected_k,
        len,
        pos,
        parent,
        class,
        xxh3: xxh3.to_string(),
        durability,
        seg: String::new(),
        seg_off: 0,
        mac: String::new(),
    })
}

/// Reconcile one namespace: adopt valid orphan objects and isolate/delete invalid ones.
enum HeadOutcome {
    Missing,
    Transient,
    Invalid,
    Adopt(ObjMeta),
    Error(String),
}

pub async fn reconcile_ns(
    state: &KvcatState,
    ns: &str,
    now_ms: u64,
) -> Result<ReconcileReport, String> {
    use futures::StreamExt;
    const HEAD_CONCURRENCY: usize = 8;
    const SHARD_COUNT: u8 = 16;
    const ABSENT_GRACE_MS: u64 = 15 * 60 * 1000;
    let t0 = Instant::now();
    let was_truncated = state
        .namespaces
        .read()
        .unwrap()
        .get(ns)
        .map(|s| s.truncated.is_some())
        .unwrap_or(false);
    let store = state
        .store
        .clone()
        .ok_or_else(|| "no object store".to_string())?;
    let main_bucket = state.cfg.s3_bucket.clone();
    let mut report = ReconcileReport::default();
    let pages_per_s = state.cfg.parsed_features.reconcile_pages_per_s.max(1) as u64;
    let mut page_credit: i64 = 64;
    let page_interval_ms = (1000 / pages_per_s).max(1);
    let started_cutoff = now_ms.saturating_sub(ABSENT_GRACE_MS);
    let mut buckets: Vec<(String, bool)> = vec![(main_bucket.clone(), false)];
    if let Some(tb) = state.cfg.temp_bucket.as_deref() {
        let tb = tb.trim();
        if !tb.is_empty() && tb != main_bucket {
            buckets.push((tb.to_string(), true));
        }
    }
    for (bucket, is_temp_bucket) in buckets {
        let mut shard: u8 = 0;
        while shard < SHARD_COUNT {
            let prefix = format!("kv/{ns}/{shard:x}");
            let mut seen: HashSet<String> = HashSet::new();
            let mut token: Option<String> = None;
            loop {
                if page_credit <= 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(page_interval_ms)).await;
                } else {
                    page_credit -= 1;
                }
                let res = state
                    .s3_timeout(store.list(&bucket, Some(&prefix), Some(1000), token.as_deref()))
                    .await
                    .map_err(|e| e.to_string())?;
                if res.status != 200 {
                    return Err(format!("list status {}", res.status));
                }
                report.scanned += res.keys.len() as u64;
                let unknown: Vec<(String, String)> = {
                    let map = state.namespaces.read().unwrap();
                    let st = map.get(ns);
                    let mut unknown = Vec::new();
                    for entry in &res.keys {
                        let obj_key = &entry.key;
                        let Ok((got_ns, _, _)) = parse_object_key(obj_key) else {
                            report.isolated += 1;
                            continue;
                        };
                        if got_ns != ns || got_ns.starts_with('_') {
                            report.isolated += 1;
                            continue;
                        }
                        if deletable_row_key(ns, obj_key).is_err() {
                            report.isolated += 1;
                            continue;
                        }
                        let k_id =
                            key_id_from_object_key(obj_key).unwrap_or_else(|| obj_key.clone());
                        seen.insert(k_id.clone());
                        let known = st.and_then(|st| st.objs.get(&k_id));
                        let restore_tomb = was_truncated
                            && !is_temp_bucket
                            && known
                                .map(|o| match o.state {
                                    ObjState::Tomb { at_ms } => {
                                        entry.last_modified.map(|lm| lm > at_ms).unwrap_or(true)
                                    }
                                    _ => false,
                                })
                                .unwrap_or(false);
                        let already_known = known
                            .map(|o| matches!(o.state, ObjState::Present | ObjState::Tomb { .. }))
                            .unwrap_or(false);
                        if !already_known || restore_tomb {
                            unknown.push((k_id, obj_key.clone()));
                        }
                    }
                    unknown
                };
                if !unknown.is_empty() {
                    let ns_name = ns.to_string();
                    let results: Vec<(String, String, HeadOutcome)> =
                        futures::stream::iter(unknown)
                            .map(|(k_id, obj_key)| {
                                let store = store.clone();
                                let bucket = bucket.clone();
                                let ns_name = ns_name.clone();
                                async move {
                                    let outcome = match state
                                        .s3_timeout(store.head(&bucket, &obj_key))
                                        .await
                                    {
                                        Err(e) => HeadOutcome::Error(e.to_string()),
                                        Ok(head) if head.status == 404 => HeadOutcome::Missing,
                                        Ok(head) if head.status != 200 => HeadOutcome::Transient,
                                        Ok(head) => {
                                            match parse_adopt_meta(&ns_name, &obj_key, &head) {
                                                Some(mut meta) => {
                                                    if is_temp_bucket {
                                                        meta.durability = "temp".into();
                                                    }
                                                    HeadOutcome::Adopt(meta)
                                                }
                                                None => HeadOutcome::Invalid,
                                            }
                                        }
                                    };
                                    (k_id, obj_key, outcome)
                                }
                            })
                            .buffer_unordered(HEAD_CONCURRENCY)
                            .collect()
                            .await;
                    let mut adopt_candidates: Vec<ObjMeta> = Vec::new();
                    let mut orphan_keys: Vec<String> = Vec::new();
                    for (k_id, obj_key, outcome) in results {
                        match outcome {
                            HeadOutcome::Error(e) => return Err(e),
                            HeadOutcome::Missing => {
                                if was_truncated && !is_temp_bucket {
                                    report.isolated += 1;
                                }
                            }
                            HeadOutcome::Transient => report.isolated += 1,
                            HeadOutcome::Invalid => {
                                if is_temp_bucket || was_truncated {
                                    report.isolated += 1;
                                } else if deletable_row_key(ns, &obj_key).is_ok() {
                                    report.isolated += 1;
                                    orphan_keys.push(k_id.clone());
                                } else {
                                    report.isolated += 1;
                                }
                            }
                            HeadOutcome::Adopt(meta) => adopt_candidates.push(meta),
                        }
                    }
                    if !adopt_candidates.is_empty() || !orphan_keys.is_empty() {
                        state.ensure_ns(ns);
                        let mut map = state.namespaces.write().unwrap();
                        if let Some(st) = map.get_mut(ns) {
                            for meta in adopt_candidates {
                                let active_claim = st
                                    .claims
                                    .get(&meta.key)
                                    .map(|c| c.exp_ms > now_ms)
                                    .unwrap_or(false);
                                if active_claim {
                                    continue;
                                }
                                let is_restore = st
                                    .objs
                                    .get(&meta.key)
                                    .map(|o| matches!(o.state, ObjState::Tomb { .. }))
                                    .unwrap_or(false);
                                if st.insert_present(&meta.key, &meta, now_ms, now_ms) || is_restore
                                {
                                    report.adopted += 1;
                                }
                            }
                            for k_id in orphan_keys {
                                st.insert_orphan_tomb(&k_id, now_ms);
                            }
                        }
                    }
                }
                match res.next_token {
                    Some(t) => token = Some(t),
                    None => break,
                }
            }
            if !is_temp_bucket {
                let mut absent: Vec<crate::state::PendingVerify> = Vec::new();
                {
                    let map = state.namespaces.read().unwrap();
                    if let Some(st) = map.get(ns) {
                        for (k, o) in &st.objs {
                            if !matches!(o.state, ObjState::Present)
                                || o.t_store > started_cutoff
                                || seen.contains(k)
                            {
                                continue;
                            }
                            // Only this shard's keys belong to this reverse
                            // check; other shards are checked when listed.
                            let key_shard = k
                                .as_bytes()
                                .first()
                                .and_then(|b| (*b as char).to_digit(16))
                                .map(|d| d as u8);
                            if key_shard != Some(shard) {
                                continue;
                            }
                            let eff = o.durability.bucket(&state.cfg);
                            if eff != bucket {
                                continue;
                            }
                            if kvs3_common::key::parse_key_id(k).is_ok()
                                && (o.durability == Durability::Temp) == is_temp_bucket
                            {
                                absent.push(crate::state::PendingVerify {
                                    ns: ns.to_string(),
                                    key: k.clone(),
                                    corrupt: false,
                                    reason: "404".to_string(),
                                    instance: String::new(),
                                    at_ms: now_ms,
                                    attempts: 0,
                                    gen: o.gen,
                                });
                            }
                        }
                    }
                }
                if !absent.is_empty() {
                    let mut q = state.pending_verify.lock().unwrap();
                    for item in absent {
                        let id = (item.ns.clone(), item.key.clone());
                        if q.len() < state.cfg.verify_max_queue || q.contains_key(&id) {
                            q.entry(id).or_insert(item);
                        }
                    }
                }
            }
            shard += 1;
        }
    }

    // Reached only after every shard in every bucket listed successfully;
    // earlier errors propagate and leave the truncated flag to retry next pass.
    if was_truncated {
        let mut map = state.namespaces.write().unwrap();
        if let Some(st) = map.get_mut(ns) {
            st.truncated = None;
        }
        drop(map);
        state.mark_dirty(ns, now_ms);
    }

    if state.cfg.parsed_features.segment_v1_unsafe && !was_truncated {
        sweep_segments(state, ns, now_ms, &mut report).await?;
    }
    {
        let map = state.namespaces.read().unwrap();
        let p: u64 = map.values().map(|s| s.present_count()).sum();
        state.metrics.objects.store(p, Ordering::Relaxed);
    }
    state.metrics.reconcile_seconds.observe(t0.elapsed());
    Ok(report)
}

/// Sweep unreferenced segment objects for one namespace. Only objects whose
/// embedded creation timestamp is older than 1h are deleted (guards the
/// PUT-before-publish window); objects referenced by any Present chunk are
/// kept, and unparseable keys are ignored conservatively. LIST failures are
/// returned as errors like the kv/ reconcile path.
async fn sweep_segments(
    state: &KvcatState,
    ns: &str,
    now_ms: u64,
    report: &mut ReconcileReport,
) -> Result<(), String> {
    let store = state
        .store
        .clone()
        .ok_or_else(|| "no object store".to_string())?;
    const SEG_GRACE_MS: u64 = 3_600_000;
    let cutoff = now_ms.saturating_sub(SEG_GRACE_MS);
    let main_bucket = state.cfg.s3_bucket.clone();
    let mut buckets = vec![main_bucket.clone()];
    if let Some(tb) = state.cfg.temp_bucket.as_deref() {
        let tb = tb.trim();
        if !tb.is_empty() && tb != main_bucket {
            buckets.push(tb.to_string());
        }
    }
    let prefix = seg_prefix(ns);
    for bucket in buckets {
        let mut token: Option<String> = None;
        let mut orphans: Vec<String> = Vec::new();
        loop {
            let res = state
                .s3_timeout(store.list(&bucket, Some(&prefix), Some(1000), token.as_deref()))
                .await
                .map_err(|e| e.to_string())?;
            if res.status != 200 {
                return Err(format!("list seg status {}", res.status));
            }
            report.seg_scanned += res.keys.len() as u64;
            let referenced: std::collections::HashSet<String> = {
                let map = state.namespaces.read().unwrap();
                let mut set = std::collections::HashSet::new();
                if let Some(st) = map.get(ns) {
                    for o in st.objs.values() {
                        if matches!(o.state, ObjState::Present) && !o.seg.is_empty() {
                            set.insert(o.seg.clone());
                        }
                    }
                }
                set
            };
            for entry in &res.keys {
                let Ok(parts) = parse_segment_object_key(&entry.key) else {
                    continue;
                };
                if parts.ns != ns || parts.ts_ms >= cutoff {
                    continue;
                }
                if referenced.contains(&entry.key) || orphans.contains(&entry.key) {
                    continue;
                }
                orphans.push(entry.key.clone());
            }
            match res.next_token {
                Some(t) => token = Some(t),
                None => break,
            }
        }
        for chunk in orphans.chunks(1000) {
            let keys: Vec<String> = {
                let map = state.namespaces.read().unwrap();
                let mut referenced = std::collections::HashSet::new();
                if let Some(st) = map.get(ns) {
                    for o in st.objs.values() {
                        if matches!(o.state, ObjState::Present) && !o.seg.is_empty() {
                            referenced.insert(o.seg.clone());
                        }
                    }
                }
                chunk
                    .iter()
                    .filter(|k| !referenced.contains(*k))
                    .cloned()
                    .collect()
            };
            if keys.is_empty() {
                continue;
            }
            let mut delegatable = Vec::new();
            for k in &keys {
                match deletable_seg_key(ns, k) {
                    Ok(dk) => delegatable.push(dk),
                    Err(_) => {
                        state
                            .metrics
                            .delete_key_rejected_total
                            .fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            if delegatable.is_empty() {
                continue;
            }
            let outcomes = delete_checked(state, &bucket, &delegatable).await;
            let n = outcomes
                .iter()
                .filter(|o| matches!(o, KeyOutcome::Deleted | KeyOutcome::Missing))
                .count() as u64;
            report.seg_deleted += n;
            state
                .metrics
                .delete_objects_total
                .fetch_add(n, Ordering::Relaxed);
        }
    }
    Ok(())
}

/// Reconcile every known namespace (or a single one if provided).
/// Discover namespaces present in the data bucket by listing the kv/ prefix.
pub async fn discover_namespaces(state: &KvcatState) -> Vec<String> {
    let Some(store) = state.store.clone() else {
        return Vec::new();
    };
    let main_bucket = state.cfg.s3_bucket.clone();
    let mut buckets = vec![main_bucket.clone()];
    if let Some(tb) = state.cfg.temp_bucket.as_deref() {
        let tb = tb.trim();
        if !tb.is_empty() && tb != main_bucket {
            buckets.push(tb.to_string());
        }
    }
    let mut out: Vec<String> = Vec::new();
    for bucket in buckets {
        let mut token: Option<String> = None;
        loop {
            let res = match state
                .s3_timeout(store.list(&bucket, Some("kv/"), Some(1000), token.as_deref()))
                .await
            {
                Ok(r) if r.status == 200 => r,
                _ => break,
            };
            for e in &res.keys {
                if let Ok((ns, _, _)) = parse_object_key(&e.key) {
                    if !ns.is_empty() && !ns.starts_with('_') && !out.contains(&ns) {
                        out.push(ns);
                    }
                }
            }
            match res.next_token {
                Some(t) => token = Some(t),
                None => break,
            }
        }
        // Also discover namespaces that only have packed segment objects,
        // unless the legacy segment path is disabled by the interlock.
        if state.cfg.parsed_features.segment_v1_unsafe {
            let mut token: Option<String> = None;
            loop {
                let res = match state
                    .s3_timeout(store.list(&bucket, Some("seg/"), Some(1000), token.as_deref()))
                    .await
                {
                    Ok(r) if r.status == 200 => r,
                    _ => break,
                };
                for e in &res.keys {
                    if let Ok(p) = parse_segment_object_key(&e.key) {
                        if !p.ns.is_empty() && !out.contains(&p.ns) {
                            out.push(p.ns);
                        }
                    }
                }
                match res.next_token {
                    Some(t) => token = Some(t),
                    None => break,
                }
            }
        }
    }
    out.sort();
    out
}

pub async fn reconcile_all(
    state: &KvcatState,
    now_ms: u64,
    discover: bool,
) -> Vec<(String, ReconcileReport)> {
    let mut namespaces: Vec<String> = state.namespaces.read().unwrap().keys().cloned().collect();
    if let Some(store) = state.store.clone() {
        let persisted = crate::snapshot::list_persisted_namespaces_checked(
            &store,
            &state.cfg.kvcat_meta_bucket,
            &state.cfg.s3_bucket,
            state.cfg.s3_timeout_ms,
        )
        .await
        .unwrap_or_default();
        for ns in persisted {
            if !namespaces.contains(&ns) {
                namespaces.push(ns);
            }
        }
    }
    // Full-bucket discovery is expensive; only do it on startup (or when
    // explicitly requested). Routine hourly passes rely on known namespaces
    // plus the persisted namespace list.
    if discover {
        for ns in discover_namespaces(state).await {
            if !namespaces.contains(&ns) {
                namespaces.push(ns);
            }
        }
    }
    // Background loops act per namespace as soon as it leaves Loading.
    namespaces.retain(|ns| {
        !matches!(
            state.boot.gate_for(ns),
            crate::boot::Gate::Loading | crate::boot::Gate::Failed
        )
    });
    namespaces.sort();
    let mut out = Vec::new();
    for ns in namespaces {
        if let Ok(r) = reconcile_ns(state, &ns, now_ms).await {
            out.push((ns, r));
        }
    }
    out
}

pub fn valid_meta_map(ns: &str, key: &str) -> BTreeMap<String, String> {
    let mut m = BTreeMap::new();
    m.insert("kv-ns".into(), ns.into());
    m.insert("kv-key".into(), key.into());
    m
}

#[cfg(test)]
#[path = "tests/reconcile.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/reconcile_discovery.rs"]
mod discovery_tests;

#[cfg(test)]
#[path = "tests/reconcile_durability.rs"]
mod durability_tests;
