use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::time::Instant;

use kvs3_common::key::{
    deletable_row_key, deletable_seg_key, key_id, parse_object_key, parse_segment_object_key,
    seg_prefix, DeletableKey,
};
use kvs3_common::proto::ObjMeta;
use kvs3_common::s3::GetObject;

use crate::deleter::{delete_checked, KeyOutcome};
use crate::state::{KvcatState, ObjState};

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

fn key_id_from_object_key(object_key: &str) -> Option<String> {
    let (_ns, hash, group) = parse_object_key(object_key).ok()?;
    Some(format!("{}-g{}", hex::encode(&hash), group))
}

fn parse_adopt_meta(ns: &str, object_key: &str, head: &GetObject) -> Option<ObjMeta> {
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
    let prefix = format!("kv/{ns}/");
    let mut report = ReconcileReport::default();
    let mut invalid_keys: Vec<(String, DeletableKey)> = Vec::new();
    // Reconcile both the main bucket and (when configured and distinct) the
    // temp bucket. Temp-bucket objects are only adopted into state; orphan
    // isolation/deletion remains main-bucket only.
    let mut buckets: Vec<(String, bool)> = vec![(main_bucket.clone(), false)];
    if let Some(tb) = state.cfg.temp_bucket.as_deref() {
        let tb = tb.trim();
        if !tb.is_empty() && tb != main_bucket {
            buckets.push((tb.to_string(), true));
        }
    }
    for (bucket, is_temp_bucket) in buckets {
        let mut token: Option<String> = None;
        loop {
            let res = state
                .s3_timeout(store.list(&bucket, Some(&prefix), Some(1000), token.as_deref()))
                .await
                .map_err(|e| e.to_string())?;
            if res.status != 200 {
                return Err(format!("list status {}", res.status));
            }
            report.scanned += res.keys.len() as u64;
            // Check all page entries for already-known keys under a single
            // namespaces read lock instead of locking per entry.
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
                    let k_id = key_id_from_object_key(obj_key).unwrap_or_else(|| obj_key.clone());
                    let already_known = st
                        .and_then(|st| st.objs.get(&k_id))
                        .map(|o| matches!(o.state, ObjState::Present | ObjState::Tomb { .. }))
                        .unwrap_or(false);
                    if !already_known {
                        unknown.push((k_id, obj_key.clone()));
                    }
                }
                unknown
            };
            if !unknown.is_empty() {
                let ns_name = ns.to_string();
                let results: Vec<(String, String, HeadOutcome)> = futures::stream::iter(unknown)
                    .map(|(k_id, obj_key)| {
                        let store = store.clone();
                        let bucket = bucket.clone();
                        let ns_name = ns_name.clone();
                        async move {
                            let outcome =
                                match state.s3_timeout(store.head(&bucket, &obj_key)).await {
                                    Err(e) => HeadOutcome::Error(e.to_string()),
                                    Ok(head) if head.status == 404 => HeadOutcome::Missing,
                                    Ok(head) if head.status != 200 => HeadOutcome::Transient,
                                    Ok(head) => match parse_adopt_meta(&ns_name, &obj_key, &head) {
                                        Some(mut meta) => {
                                            if is_temp_bucket {
                                                meta.durability = "temp".into();
                                            }
                                            HeadOutcome::Adopt(meta)
                                        }
                                        None => HeadOutcome::Invalid,
                                    },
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
                            if !is_temp_bucket {
                                if was_truncated {
                                    report.isolated += 1;
                                } else if let Ok(dk) = deletable_row_key(ns, &obj_key) {
                                    invalid_keys.push((k_id, dk));
                                } else {
                                    report.isolated += 1;
                                }
                            }
                        }
                        HeadOutcome::Transient => report.isolated += 1,
                        HeadOutcome::Invalid => {
                            if is_temp_bucket || was_truncated {
                                report.isolated += 1;
                            } else if let Ok(dk) = deletable_row_key(ns, &obj_key) {
                                orphan_keys.push(k_id.clone());
                                invalid_keys.push((k_id, dk));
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
                            if st.insert_present(&meta.key, &meta, now_ms, now_ms) {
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
    }

    if was_truncated {
        report.isolated += invalid_keys.len() as u64;
    }
    for chunk in if was_truncated {
        &[][..]
    } else {
        invalid_keys.as_slice()
    }
    .chunks(1000)
    {
        let keys: Vec<DeletableKey> = chunk.iter().map(|(_, k)| k.clone()).collect();
        let outcomes = delete_checked(state, &main_bucket, &keys).await;
        let mut removed = 0u64;
        {
            let mut map = state.namespaces.write().unwrap();
            if let Some(st) = map.get_mut(ns) {
                for ((k, _), outcome) in chunk.iter().zip(outcomes.iter()) {
                    if matches!(outcome, KeyOutcome::Deleted | KeyOutcome::Missing)
                        && st
                            .objs
                            .get(k)
                            .map(|o| matches!(o.state, ObjState::Tomb { .. }))
                            .unwrap_or(false)
                        && st.purge(k)
                    {
                        removed += 1;
                    }
                }
            }
        }
        report.isolated += chunk.len() as u64;
        report.deleted += removed;
        state
            .metrics
            .delete_objects_total
            .fetch_add(removed, Ordering::Relaxed);
        state.metrics.orphans.fetch_add(removed, Ordering::Relaxed);
    }
    if state.cfg.parsed_features.segment_v1_unsafe && !was_truncated {
        sweep_segments(state, ns, now_ms, &mut report).await?;
    }
    {
        let map = state.namespaces.read().unwrap();
        let p: u64 = map.values().map(|s| s.present_count()).sum();
        state.metrics.objects.store(p, Ordering::Relaxed);
    }
    if was_truncated {
        // One successful reconcile round adopts the namespace and clears the
        // truncated marker so normal deletion may resume.
        let mut map = state.namespaces.write().unwrap();
        if let Some(st) = map.get_mut(ns) {
            st.truncated = None;
        }
        drop(map);
        state.mark_dirty(ns, now_ms);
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
mod tests {
    use super::*;
    use std::sync::Arc;

    use kvs3_common::key::object_key;
    use kvs3_common::s3::memory::MemoryStore;
    use kvs3_common::s3::ObjectStore;

    use crate::config::Config;

    fn cfg() -> Config {
        let mut c = Config {
            s3_endpoint: "http://127.0.0.1:9100".into(),
            s3_bucket: "kv".into(),
            kvcat_meta_bucket: "meta".into(),
            ..Default::default()
        };
        c.parsed_features.segment_v1_unsafe = true;
        c
    }

    fn object_key_for(ns: &str, n: u8) -> (String, String) {
        let hash: Vec<u8> = (0..32).map(|i| n.wrapping_add(i)).collect();
        let obj = object_key(ns, &hash, 0).unwrap();
        let k = format!("{}-g0", hex::encode(&hash));
        (obj, k)
    }

    fn valid_meta(ns: &str, k: &str) -> BTreeMap<String, String> {
        let mut m = BTreeMap::new();
        m.insert("kv-fmt".into(), "1".into());
        m.insert("kv-ns".into(), ns.into());
        m.insert("kv-key".into(), k.into());
        m.insert("kv-len".into(), "4".into());
        m.insert("kv-xxh3".into(), "abcd".into());
        m.insert("kv-pos".into(), "128".into());
        m.insert("kv-parent".into(), "-".into());
        m.insert("kv-class".into(), "auto".into());
        m
    }

    #[tokio::test]
    async fn adopt_valid_and_isolate_invalid() {
        let store = Arc::new(MemoryStore::new());
        let state = KvcatState::new(cfg(), Some(store.clone()));
        let (ok_obj, ok_k) = object_key_for("ns", 1);
        store.put_sync("kv", &ok_obj, b"data".to_vec(), valid_meta("ns", &ok_k));
        // Invalid: wrong ns metadata.
        let (bad_obj, bad_k) = object_key_for("ns", 2);
        store.put_sync(
            "kv",
            &bad_obj,
            b"data".to_vec(),
            valid_meta("other", &bad_k),
        );
        // Invalid: missing metadata.
        let (bad2_obj, _bad2_k) = object_key_for("ns", 3);
        store.put_sync("kv", &bad2_obj, b"data".to_vec(), BTreeMap::new());
        let r = reconcile_ns(&state, "ns", 1000).await.unwrap();
        assert_eq!(r.scanned, 3);
        assert_eq!(r.adopted, 1);
        assert_eq!(r.isolated, 2);
        assert_eq!(r.deleted, 2);
        {
            let map = state.namespaces.read().unwrap();
            let ns = map.get("ns").unwrap();
            assert!(ns.objs.contains_key(&ok_k));
            assert!(!ns.objs.contains_key(&bad_k));
            assert!(!ns.objs.values().any(|o| o.xxh3.is_empty()));
            assert_eq!(ns.objs[&ok_k].len, 4);
        }
        assert_eq!(state.metrics.objects.load(Ordering::Relaxed), 1);
        assert_eq!(
            state.metrics.delete_objects_total.load(Ordering::Relaxed),
            2
        );
        // Objects deleted from store.
        assert_eq!(store.get_sync("kv", &bad_obj), None);
        assert_eq!(store.get_sync("kv", &bad2_obj), None);
        assert!(store.get_sync("kv", &ok_obj).is_some());
        // Second reconcile skips already present object.
        let r2 = reconcile_ns(&state, "ns", 2000).await.unwrap();
        assert_eq!(r2.scanned, 1);
        assert_eq!(r2.adopted, 0);
        assert_eq!(state.metrics.reconcile_seconds.count(), 2);
    }

    #[tokio::test]
    async fn claim_blocks_adoption_and_errors() {
        let store = Arc::new(MemoryStore::new());
        let state = KvcatState::new(cfg(), Some(store.clone()));
        let (obj, k) = object_key_for("ns", 9);
        store.put_sync("kv", &obj, b"data".to_vec(), valid_meta("ns", &k));
        state.claim("ns", "owner", 60, &[k], 1000);
        let r = reconcile_ns(&state, "ns", 2000).await.unwrap();
        assert_eq!(r.adopted, 0);
        // After claim expiry it is adopted.
        state
            .namespaces
            .write()
            .unwrap()
            .get_mut("ns")
            .unwrap()
            .claims
            .clear();
        let r = reconcile_ns(&state, "ns", 2000).await.unwrap();
        assert_eq!(r.adopted, 1);
        // No store -> error.
        let state2 = KvcatState::new(cfg(), None);
        assert!(reconcile_ns(&state2, "ns", 0).await.is_err());
        // Error from list -> error.
        struct ListFail;
        #[async_trait::async_trait]
        impl ObjectStore for ListFail {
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
        let state3 = KvcatState::new(cfg(), Some(Arc::new(ListFail)));
        assert!(reconcile_ns(&state3, "ns", 0).await.is_err());
        // reconcile_all runs for known ns.
        let store2 = Arc::new(MemoryStore::new());
        let state4 = KvcatState::new(cfg(), Some(store2));
        state4.ensure_ns("a");
        let all = reconcile_all(&state4, 10, true).await;
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].0, "a");
        // valid_meta_map helper
        let m = valid_meta_map("ns", "k");
        assert_eq!(m.get("kv-ns").unwrap(), "ns");
    }
}

#[cfg(test)]
mod discovery_tests {
    use super::*;
    use kvs3_common::key::object_key;
    use kvs3_common::s3::memory::MemoryStore;
    use kvs3_common::s3::ObjectStore;
    use std::sync::Arc;

    use crate::config::Config;

    #[tokio::test]
    async fn reconcile_all_discovers_namespace_from_bucket_objects() {
        let store = Arc::new(MemoryStore::new());
        let cfg = Config {
            s3_endpoint: "http://127.0.0.1:9100".into(),
            s3_bucket: "kv".into(),
            kvcat_meta_bucket: "meta".into(),
            ..Default::default()
        };
        let state = KvcatState::new(cfg, Some(store.clone()));
        let hash = vec![9u8; 32];
        let obj = object_key("discns", &hash, 0).unwrap();
        let kid = kvs3_common::key::key_id(&hash, 0).unwrap();
        let mut meta = BTreeMap::new();
        meta.insert("kv-fmt".into(), "1".into());
        meta.insert("kv-ns".into(), "discns".into());
        meta.insert("kv-key".into(), kid);
        meta.insert("kv-len".into(), "4".into());
        meta.insert("kv-xxh3".into(), "abcd".into());
        meta.insert("kv-pos".into(), "64".into());
        meta.insert("kv-parent".into(), "-".into());
        meta.insert("kv-class".into(), "auto".into());
        store.put_sync("kv", &obj, b"data".to_vec(), meta);
        store.put_sync("kv", "kv/not-an-object", b"x".to_vec(), BTreeMap::new());
        let discovered = discover_namespaces(&state).await;
        assert_eq!(discovered, vec!["discns".to_string()]);
        // discover=false skips the full-bucket LIST and finds nothing new.
        let no_disc = reconcile_all(&state, 1000, false).await;
        assert!(no_disc.is_empty());
        let all = reconcile_all(&state, 1000, true).await;
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].0, "discns");
        assert_eq!(all[0].1.adopted, 1);
        assert_eq!(
            state.namespaces.read().unwrap()["discns"].present_count(),
            1
        );
        let state2 = KvcatState::new(
            Config {
                s3_endpoint: "http://x".into(),
                s3_bucket: "kv".into(),
                kvcat_meta_bucket: "meta".into(),
                ..Default::default()
            },
            None,
        );
        assert!(discover_namespaces(&state2).await.is_empty());
    }
    struct CountingHeadStore {
        inner: MemoryStore,
        heads: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl ObjectStore for CountingHeadStore {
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
            self.heads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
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
    async fn reconcile_skips_head_for_known_and_batches_adoption() {
        let store = Arc::new(CountingHeadStore {
            inner: MemoryStore::new(),
            heads: std::sync::atomic::AtomicUsize::new(0),
        });
        let cfg = Config {
            s3_endpoint: "http://127.0.0.1:9100".into(),
            s3_bucket: "kv".into(),
            kvcat_meta_bucket: "meta".into(),
            ..Default::default()
        };
        let state = KvcatState::new(cfg, Some(store.clone()));
        let mut kids = Vec::new();
        for i in 1..=8u8 {
            let hash: Vec<u8> = (0..32).map(|j| i.wrapping_add(j)).collect();
            let obj = object_key("ns", &hash, 0).unwrap();
            let kid = kvs3_common::key::key_id(&hash, 0).unwrap();
            let mut m = BTreeMap::new();
            m.insert("kv-fmt".into(), "1".into());
            m.insert("kv-ns".into(), "ns".into());
            m.insert("kv-key".into(), kid.clone());
            m.insert("kv-len".into(), "4".into());
            m.insert("kv-xxh3".into(), "abcd".into());
            m.insert("kv-pos".into(), "128".into());
            m.insert("kv-parent".into(), "-".into());
            m.insert("kv-class".into(), "auto".into());
            store.inner.put_sync("kv", &obj, b"data".to_vec(), m);
            kids.push(kid);
        }
        let r = reconcile_ns(&state, "ns", 1000).await.unwrap();
        assert_eq!(r.adopted, 8);
        assert_eq!(store.heads.load(std::sync::atomic::Ordering::SeqCst), 8);
        // Second pass: all keys known -> no HEADs at all.
        let r2 = reconcile_ns(&state, "ns", 2000).await.unwrap();
        assert_eq!(r2.scanned, 8);
        assert_eq!(r2.adopted, 0);
        assert_eq!(store.heads.load(std::sync::atomic::Ordering::SeqCst), 8);
        assert_eq!(state.namespaces.read().unwrap()["ns"].present_count(), 8);
        let _ = kids;
    }
}

#[cfg(test)]
mod durability_tests {
    use super::*;
    use kvs3_common::key::{key_id, object_key};
    use kvs3_common::s3::memory::MemoryStore;
    use std::sync::Arc;

    use crate::config::Config;
    use crate::state::Durability;

    fn cfg() -> Config {
        let mut c = Config {
            s3_endpoint: "http://127.0.0.1:9100".into(),
            s3_bucket: "kv".into(),
            temp_bucket: Some("kv-temp".into()),
            kvcat_meta_bucket: "meta".into(),
            ..Default::default()
        };
        c.parsed_features.segment_v1_unsafe = true;
        c
    }

    fn valid_meta(ns: &str, k: &str, durab: Option<&str>) -> BTreeMap<String, String> {
        let mut m = BTreeMap::new();
        m.insert("kv-fmt".into(), "1".into());
        m.insert("kv-ns".into(), ns.into());
        m.insert("kv-key".into(), k.into());
        m.insert("kv-len".into(), "4".into());
        m.insert("kv-xxh3".into(), "abcd".into());
        m.insert("kv-pos".into(), "128".into());
        m.insert("kv-parent".into(), "-".into());
        m.insert("kv-class".into(), "auto".into());
        if let Some(d) = durab {
            m.insert("kv-durability".into(), d.into());
        }
        m
    }

    #[tokio::test]
    async fn reconcile_lists_main_and_temp_buckets_and_adopts_temp_objects() {
        let store = Arc::new(MemoryStore::new());
        let state = KvcatState::new(cfg(), Some(store.clone()));
        let h1 = vec![31u8; 32];
        let h2 = vec![32u8; 32];
        let h3 = vec![33u8; 32];
        let k1 = key_id(&h1, 0).unwrap();
        let k2 = key_id(&h2, 0).unwrap();
        let k3 = key_id(&h3, 0).unwrap();
        let o1 = object_key("ns", &h1, 0).unwrap();
        let o2 = object_key("ns", &h2, 0).unwrap();
        let o3 = object_key("ns", &h3, 0).unwrap();
        store.put_sync(
            "kv",
            &o1,
            b"data".to_vec(),
            valid_meta("ns", &k1, Some("durable")),
        );
        store.put_sync(
            "kv-temp",
            &o2,
            b"data".to_vec(),
            valid_meta("ns", &k2, Some("temp")),
        );
        // Invalid metadata in temp bucket: must not be deleted (main only).
        store.put_sync(
            "kv-temp",
            &o3,
            b"data".to_vec(),
            valid_meta("other", &k3, Some("temp")),
        );
        let r = reconcile_ns(&state, "ns", 1000).await.unwrap();
        assert_eq!(r.scanned, 3);
        assert_eq!(r.adopted, 2);
        assert_eq!(r.isolated, 1);
        assert_eq!(r.deleted, 0);
        assert!(store.get_sync("kv-temp", &o3).is_some());
        {
            let map = state.namespaces.read().unwrap();
            let ns = map.get("ns").unwrap();
            assert_eq!(ns.objs[&k1].durability, Durability::Durable);
            assert_eq!(ns.objs[&k2].durability, Durability::Temp);
            assert!(!ns.objs.contains_key(&k3));
            assert!(ns.temp_index.contains(&(1000, k2.clone())));
        }
        let r2 = reconcile_ns(&state, "ns", 2000).await.unwrap();
        assert_eq!(r2.scanned, 3);
        assert_eq!(r2.adopted, 0);
        assert_eq!(r2.deleted, 0);
    }

    #[tokio::test]
    async fn discover_namespaces_includes_temp_bucket() {
        let store = Arc::new(MemoryStore::new());
        let state = KvcatState::new(cfg(), Some(store.clone()));
        let h = vec![41u8; 32];
        let k = key_id(&h, 0).unwrap();
        let obj = object_key("temp-only-ns", &h, 0).unwrap();
        store.put_sync(
            "kv-temp",
            &obj,
            b"data".to_vec(),
            valid_meta("temp-only-ns", &k, Some("temp")),
        );
        assert_eq!(discover_namespaces(&state).await, vec!["temp-only-ns"]);
    }

    #[tokio::test]
    async fn segment_sweep_deletes_only_old_unreferenced_and_discovery_finds_seg_namespaces() {
        let store = Arc::new(MemoryStore::new());
        let state = KvcatState::new(cfg(), Some(store.clone()));
        let now = 100_000_000u64;
        let h = vec![7u8; 32];
        let old = kvs3_common::key::segment_object_key(
            "ns",
            &h,
            now - 3_600_001,
            "0000000000000001",
            "job",
            0,
        )
        .unwrap();
        let recent = kvs3_common::key::segment_object_key(
            "ns",
            &h,
            now - 1000,
            "0000000000000001",
            "job",
            1,
        )
        .unwrap();
        let referenced = kvs3_common::key::segment_object_key(
            "ns",
            &h,
            now - 7_200_000,
            "0000000000000001",
            "job",
            2,
        )
        .unwrap();
        let temp_old = kvs3_common::key::segment_object_key(
            "ns",
            &h,
            now - 3_600_001,
            "0000000000000001",
            "job",
            3,
        )
        .unwrap();
        let unknown = "seg/ns/aa/bb/not-a-timestamp-job-4.seg";
        for k in [&old, &recent, &referenced] {
            store.put_sync("kv", k, b"x".to_vec(), BTreeMap::new());
        }
        store.put_sync("kv-temp", &temp_old, b"x".to_vec(), BTreeMap::new());
        store.put_sync("kv", unknown, b"x".to_vec(), BTreeMap::new());
        let meta = ObjMeta {
            key: key_id(&h, 0).unwrap(),
            len: 4,
            pos: 1,
            parent: "-".into(),
            class: "auto".into(),
            xxh3: "aa".into(),
            durability: String::new(),
            seg: referenced.clone(),
            seg_off: 0,
            mac: "mm".into(),
        };
        state.publish("ns", "i", &[meta], now);
        let r = reconcile_ns(&state, "ns", now).await.unwrap();
        assert_eq!(r.scanned, 0);
        assert_eq!(r.seg_scanned, 5);
        assert_eq!(r.seg_deleted, 2);
        assert!(store.get_sync("kv", &old).is_none());
        assert!(store.get_sync("kv-temp", &temp_old).is_none());
        assert!(store.get_sync("kv", &recent).is_some());
        assert!(store.get_sync("kv", &referenced).is_some());
        assert!(store.get_sync("kv", unknown).is_some());
        // Segment-only namespace is discoverable via the seg/ prefix.
        let store2 = Arc::new(MemoryStore::new());
        let state2 = KvcatState::new(cfg(), Some(store2.clone()));
        let seg_only = kvs3_common::key::segment_object_key(
            "seg-only",
            &h,
            1234,
            "0123456789abcdef",
            "job",
            0,
        )
        .unwrap();
        store2.put_sync("kv", &seg_only, b"x".to_vec(), BTreeMap::new());
        assert_eq!(discover_namespaces(&state2).await, vec!["seg-only"]);
    }
}
