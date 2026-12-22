use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::time::Duration;

use kvs3_common::key::{object_key, parse_key_id};
use kvs3_common::xxh3::xxh3_hex;

use crate::dwpd;
use crate::state::{KvcatState, ObjState, PendingVerify, FRONTIER_TTL_MS};

fn object_key_for_kid(ns: &str, kid: &str) -> String {
    let Ok(ok) = parse_key_id(kid) else {
        return kid.to_string();
    };
    object_key(ns, &ok.block_hash, ok.group_idx).unwrap_or_else(|_| kid.to_string())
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

/// Verify kvcat absent/corrupt reports before tombstoning.
/// Returns (confirmed, rejected).
pub async fn verify_pending_tombstones(state: &KvcatState, now_ms: u64) -> (u64, u64) {
    let Some(store) = state.store.clone() else {
        return (0, 0);
    };
    if !state.cfg.verify_enabled {
        return (0, 0);
    }
    let batch: Vec<PendingVerify> = {
        let mut q = state.pending_verify.lock().unwrap();
        let keys: Vec<(String, String)> = q.keys().take(64).cloned().collect();
        keys.into_iter().filter_map(|k| q.remove(&k)).collect()
    };
    let mut confirmed = 0u64;
    let mut rejected = 0u64;
    let bucket = state.cfg.s3_bucket.clone();
    let timeout_ms = state.cfg.s3_timeout_ms.max(200);
    for item in batch {
        let obj_key = object_key_for_kid(&item.ns, &item.key);
        let head = tokio::time::timeout(
            Duration::from_millis(timeout_ms),
            store.head(&bucket, &obj_key),
        )
        .await;
        let outcome: Option<bool> = match head {
            Ok(Ok(h)) if h.status == 404 => Some(true),
            Ok(Ok(h)) if h.status == 200 => {
                if !item.corrupt {
                    Some(false)
                } else {
                    let expected = {
                        let map = state.namespaces.read().unwrap();
                        map.get(&item.ns)
                            .and_then(|st| st.objs.get(&item.key))
                            .map(|o| (o.len, o.xxh3.clone()))
                    };
                    let g = tokio::time::timeout(
                        Duration::from_millis(timeout_ms),
                        store.get(&bucket, &obj_key),
                    )
                    .await;
                    match g {
                        Ok(Ok(resp)) if resp.status == 200 => match expected {
                            Some((len, xx)) => {
                                let len_bad = resp.body.len() as u32 != len;
                                let xx_bad = !xx.is_empty() && xxh3_hex(&resp.body) != xx;
                                Some(len_bad || xx_bad)
                            }
                            None => Some(false),
                        },
                        _ => None,
                    }
                }
            }
            _ => None,
        };
        match outcome {
            Some(true) => {
                let mut map = state.namespaces.write().unwrap();
                let tomb = map
                    .get_mut(&item.ns)
                    .map(|st| st.tombstone(&item.key, now_ms))
                    .unwrap_or(false);
                if tomb {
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
                    let mut next = item.clone();
                    next.attempts = attempts;
                    q.entry(id).or_insert(next);
                } else {
                    state
                        .metrics
                        .verify_errors_total
                        .fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
    (confirmed, rejected)
}

/// One GC round: usage update, hysteresis, one-pass leaf LRU eviction, grace deletes.
pub async fn gc_tick(state: &KvcatState, now_ms: u64) -> GcReport {
    let _ = verify_pending_tombstones(state, now_ms).await;
    let usage = current_usage(state).await;
    let usage_mock = state.mock_usage_override.lock().unwrap().is_some();
    let total = effective_total(state, usage_mock).await;
    *state.metrics.usage_ratio.lock().unwrap() = usage;
    let grace_ms = state.cfg.grace_s.saturating_mul(1000);
    let ec = state.cfg.ec_factor();

    let mut report = GcReport {
        usage,
        ..Default::default()
    };

    struct Cand {
        ns: String,
        key: String,
        order: u8,
        t_access: u64,
        len: u32,
    }
    let mut candidates: Vec<Cand> = Vec::new();
    let mut total_len = 0u64;
    let mut total_present = 0u64;
    let mut total_tombs = 0u64;
    let mut tomb_phys = 0.0f64;
    {
        let map = state.namespaces.read().unwrap();
        for (ns, st) in map.iter() {
            for (k, o) in st.objs.iter() {
                match o.state {
                    ObjState::Present => {
                        total_len += o.len as u64;
                        total_present += 1;
                        if st.child_count.get(k).copied().unwrap_or(0) == 0 {
                            candidates.push(Cand {
                                ns: ns.clone(),
                                key: k.clone(),
                                order: o.class.order(),
                                t_access: o.t_access,
                                len: o.len,
                            });
                        }
                    }
                    ObjState::Tomb { .. } => {
                        total_tombs += 1;
                        tomb_phys += o.len as f64 * ec;
                    }
                }
            }
        }
    }
    report.accounted_ratio = if total > 0 {
        total_len as f64 * ec / total as f64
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
        .store(total_present, Ordering::Relaxed);
    state
        .metrics
        .tombstones
        .store(total_tombs, Ordering::Relaxed);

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

    if usage > state.cfg.hw {
        let target_phys = ((usage - state.cfg.lw) * total as f64).max(0.0);
        let need = target_phys - tomb_phys;
        if need > 0.0 {
            candidates
                .sort_by(|a, b| (a.order, a.t_access, &a.key).cmp(&(b.order, b.t_access, &b.key)));
            let mut freed = 0.0f64;
            let mut map = state.namespaces.write().unwrap();
            for c in candidates {
                if freed >= need {
                    break;
                }
                if let Some(st) = map.get_mut(&c.ns) {
                    let still_leaf = st
                        .objs
                        .get(&c.key)
                        .map(|o| {
                            matches!(o.state, ObjState::Present)
                                && st.child_count.get(&c.key).copied().unwrap_or(0) == 0
                        })
                        .unwrap_or(false);
                    if still_leaf && st.tombstone(&c.key, now_ms) {
                        freed += c.len as f64 * ec;
                        report.tombstoned += 1;
                    }
                }
            }
        }
    }

    {
        let mut map = state.namespaces.write().unwrap();
        for st in map.values_mut() {
            st.claims.retain(|_, c| c.exp_ms > now_ms);
            st.child_count.retain(|_, c| *c > 0);
            st.frontier
                .retain(|_, f| now_ms.saturating_sub(f.last_ms) <= FRONTIER_TTL_MS);
        }
    }

    let mut due: Vec<(String, String)> = Vec::new();
    {
        let mut map = state.namespaces.write().unwrap();
        for (ns, st) in map.iter_mut() {
            for (k, o) in st.objs.iter_mut() {
                if let ObjState::Tomb { at_ms } = o.state {
                    if now_ms.saturating_sub(at_ms) < grace_ms {
                        continue;
                    }
                    if o.t_access > at_ms && now_ms.saturating_sub(o.t_access) < grace_ms {
                        o.state = ObjState::Tomb { at_ms: o.t_access };
                        continue;
                    }
                    if now_ms.saturating_sub(at_ms) < grace_ms {
                        state
                            .metrics
                            .grace_violation_total
                            .fetch_add(1, Ordering::Relaxed);
                        report.grace_violations += 1;
                        continue;
                    }
                    due.push((ns.clone(), k.clone()));
                }
            }
        }
    }

    let Some(store) = state.store.clone() else {
        return report;
    };

    let bucket = state.cfg.s3_bucket.clone();
    for chunk in due.chunks(1000) {
        let keys: Vec<String> = chunk
            .iter()
            .map(|(ns, k)| object_key_for_kid(ns, k))
            .collect();
        report.delete_batches += 1;
        match store.delete_objects(&bucket, &keys).await {
            Ok(res) if res.status == 200 => {
                let deleted: HashSet<String> = res.deleted.iter().cloned().collect();
                let mut purged = 0u64;
                let mut map = state.namespaces.write().unwrap();
                for (ns, k) in chunk {
                    let ok_obj = object_key_for_kid(ns, k);
                    let no_such = res.errors.iter().any(|e| {
                        e.key == ok_obj
                            && (e.code.eq_ignore_ascii_case("NoSuchKey")
                                || e.code.eq_ignore_ascii_case("NoSuchVersion"))
                    });
                    if !deleted.contains(&ok_obj) && !no_such {
                        report.delete_errors += 1;
                        continue;
                    }
                    if let Some(st) = map.get_mut(ns) {
                        let still_tomb = st
                            .objs
                            .get(k)
                            .map(|o| matches!(o.state, ObjState::Tomb { .. }))
                            .unwrap_or(false);
                        if still_tomb && st.purge(k) {
                            report.purged += 1;
                            purged += 1;
                        }
                    }
                }
                state
                    .metrics
                    .delete_objects_total
                    .fetch_add(purged, Ordering::Relaxed);
            }
            Ok(_) => {
                report.delete_errors += 1;
            }
            Err(_) => {
                report.delete_errors += 1;
            }
        }
    }

    {
        let map = state.namespaces.read().unwrap();
        let p: u64 = map.values().map(|s| s.present_count()).sum();
        let t: u64 = map.values().map(|s| s.tombstone_count()).sum();
        state.metrics.objects.store(p, Ordering::Relaxed);
        state.metrics.tombstones.store(t, Ordering::Relaxed);
    }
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
        Config {
            s3_endpoint: "http://127.0.0.1:9100".into(),
            s3_bucket: "kv".into(),
            kvcat_meta_bucket: "meta".into(),
            total_bytes: Some(total),
            grace_s: 60,
            ..Default::default()
        }
    }

    fn meta(key: &str, parent: &str, len: u32, class: &str) -> ObjMeta {
        ObjMeta {
            key: key.into(),
            len,
            pos: 1,
            parent: parent.into(),
            class: class.into(),
            xxh3: "aa".into(),
        }
    }

    async fn seed(state: &KvcatState, objs: &[ObjMeta]) {
        let keys: Vec<String> = objs.iter().map(|o| o.key.clone()).collect();
        state.claim("n", "i", 60, &keys, 0);
        state.publish("n", "i", objs, 10);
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
        assert_eq!(r.tombstoned, 3);
        {
            let map = state.namespaces.read().unwrap();
            let ns = map.get("n").unwrap();
            assert!(matches!(ns.objs["child"].state, ObjState::Tomb { .. }));
            assert!(matches!(ns.objs["root"].state, ObjState::Present));
        }
        // Next tick: root has become a leaf, pending-tomb bytes are excluded.
        let r2 = gc_tick(&state, 6000).await;
        assert_eq!(r2.tombstoned, 1);
        let map = state.namespaces.read().unwrap();
        let ns = map.get("n").unwrap();
        assert!(matches!(ns.objs["root"].state, ObjState::Tomb { .. }));
        let order: Vec<String> = ns
            .log
            .iter()
            .flat_map(|d| d.removes.iter().cloned())
            .take(4)
            .collect();
        assert_eq!(order[0], "child");
        assert_eq!(order[1], "sess");
        assert_eq!(order[2], "shared");
        assert_eq!(order[3], "root");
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
        let state = KvcatState::new(cfg(1000), None);
        seed(&state, &[meta("k", "-", 10, "auto")]).await;
        state
            .namespaces
            .write()
            .unwrap()
            .get_mut("n")
            .unwrap()
            .tombstone("k", 0);
        *state.mock_usage_override.lock().unwrap() = Some(0.1);
        let r = gc_tick(&state, 100_000).await;
        assert_eq!(r.purged, 0);
        assert!(state.namespaces.read().unwrap()["n"].objs.contains_key("k"));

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
        seed(&state2, &[meta("k", "-", 10, "auto")]).await;
        state2
            .namespaces
            .write()
            .unwrap()
            .get_mut("n")
            .unwrap()
            .tombstone("k", 0);
        *state2.mock_usage_override.lock().unwrap() = Some(0.1);
        let r = gc_tick(&state2, 100_000).await;
        assert_eq!(r.delete_errors, 1);
        assert!(state2.namespaces.read().unwrap()["n"]
            .objs
            .contains_key("k"));
        assert_eq!(Class::Auto.as_str(), "auto");
    }
}
