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
        assert_eq!(st.log.len(), 2); // 1 batched publish delta + 1 merged remove delta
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
        // Purge persists a delete intent first, which advances seq silently;
        // it still does not append a client-visible delta.
        assert_eq!(st.seq, seq_before + 2);
        assert_eq!(st.log.len(), 2);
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
    // CS-03 T1: intact headers must not short-circuit xxh3; GET the body and
    // confirm the corrupted body (body len 3 != expected 100).
    let (confirmed, rejected) = verify_pending_tombstones(&state, 2000).await;
    assert_eq!((confirmed, rejected), (1, 0));
    assert_eq!(store.gets.load(Ordering::SeqCst), 1);
    assert!(matches!(
        state.namespaces.read().unwrap()["n"].objs[&k1].state,
        ObjState::Tomb { .. }
    ));
    // Header mismatch also GETs and confirms a corrupted body.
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

    // CS-03 T4: HEAD 404 but bucket LIST fails (missing/unauthorized bucket)
    // must not confirm or tombstone; the item is retried.
    let store4 = Arc::new(RecStore {
        head_status: 404,
        head_xxh3: String::new(),
        body: vec![],
        gets: std::sync::atomic::AtomicUsize::new(0),
        heads: std::sync::atomic::AtomicUsize::new(0),
        list_fail: true,
    });
    let state4 = Arc::new(KvcatState::new(cfg(1_000_000), Some(store4.clone())));
    seed(&state4, &[meta(&k1, "-", 100, "auto")]).await;
    state4.report("n", &rep_abs, 1000);
    let (confirmed, rejected) = verify_pending_tombstones(&state4, 2000).await;
    assert_eq!((confirmed, rejected), (0, 0));
    assert!(matches!(
        state4.namespaces.read().unwrap()["n"].objs[&k1].state,
        ObjState::Present
    ));
    assert_eq!(state4.pending_verify.lock().unwrap().len(), 1);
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
async fn repeated_delete_failures_backoff_without_poison_and_lru_claim_revives() {
    let store = Arc::new(FlakyDeleteStore {
        inner: MemoryStore::new(),
        fail_keys: std::sync::Mutex::new(std::collections::HashSet::new()),
        fail_batch: std::sync::atomic::AtomicBool::new(false),
    });
    let mut c = cfg(1_000_000);
    c.grace_s = 60;
    c.gc_max_purges_per_tick = 1;
    c.parsed_features.delete_mode = "on".into();
    let s = KvcatState::new(c, Some(store.clone()));
    let k1 = ck("k1");
    let objs = vec![meta(&k1, "-", 10, "auto")];
    seed(&s, &objs).await;
    {
        let mut map = s.namespaces.write().unwrap();
        map.get_mut("n").unwrap().tombstone_reason(&k1, 1000, "lru");
    }
    store.fail_keys.lock().unwrap().insert(ck_obj("k1"));
    *s.mock_usage_override.lock().unwrap() = Some(0.1);

    let mut now = 100_000u64;
    // AccessDenied backs off 5->300 s indefinitely with no 10-failure poison.
    for attempt in 1..=12u32 {
        let r = gc_tick(&s, now).await;
        assert_eq!(r.poisoned, 0, "attempt {attempt}");
        assert_eq!(r.delete_errors, 1, "attempt {attempt}");
        let expected = now + crate::delete::denied_backoff_ms(attempt);
        let map = s.namespaces.read().unwrap();
        let st = map.get("n").unwrap();
        match st.objs[&k1].state {
            ObjState::Tomb { at_ms } => assert_eq!(at_ms, expected),
            _ => panic!("expected tomb"),
        }
        assert!(st.due_index.contains(&(expected, k1.clone())));
        assert_eq!(st.gc_retry[&k1].failures, attempt);
        assert!(st.gc_retry_due.contains(&(expected, k1.clone())));
        assert!(!st.objs[&k1].deleting, "Denied tombstone is revivable");
        drop(map);
        now = expected;
    }
    assert_eq!(s.metrics.gc_poisoned_total.load(Ordering::Relaxed), 0);
    // X-7: an LRU tombstone after a Denied delete is revived by claim.
    assert_eq!(
        s.claim("n", "i2", 60, std::slice::from_ref(&k1), now),
        vec!["exists".to_string()]
    );
    {
        let map = s.namespaces.read().unwrap();
        let st = map.get("n").unwrap();
        assert!(matches!(st.objs[&k1].state, ObjState::Present));
        assert!(st.due_index.is_empty());
        assert!(st.gc_retry.is_empty());
        assert!(st.gc_retry_due.is_empty());
    }
    // Clear the failure; a new tombstone is then deleted on the next tick.
    store.fail_keys.lock().unwrap().clear();
    {
        let mut map = s.namespaces.write().unwrap();
        map.get_mut("n")
            .unwrap()
            .tombstone_reason(&k1, now, "admin");
    }
    let r = gc_tick(&s, now + 60_000).await;
    assert_eq!(r.purged, 1);
    assert_eq!(r.delete_errors, 0);
    let map = s.namespaces.read().unwrap();
    let st = map.get("n").expect("namespace still present");
    assert!(st.objs.is_empty());
    assert!(st.gc_retry.is_empty());
    assert!(st.gc_retry_due.is_empty());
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
    let at = 100_000 + crate::delete::UNKNOWN_BASE_MS;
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
    let next_at = 100_000 + crate::delete::UNKNOWN_BASE_MS;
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
        let t: Vec<&(String, Vec<String>)> = calls.iter().filter(|(b, _)| b == "kv-temp").collect();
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

#[tokio::test]
async fn audit_and_quarantine_gc_suppresses_all_delete_calls() {
    // Audit mode: zero DELETE requests.
    let store = Arc::new(RecordingStore {
        inner: MemoryStore::new(),
        delete_calls: std::sync::Mutex::new(Vec::new()),
    });
    let mut c = cfg(1_000_000);
    c.grace_s = 60;
    c.parsed_features.delete_mode = "audit".into();
    let s = KvcatState::new(c, Some(store.clone()));
    let key = ck("k1");
    seed(&s, &[meta(&key, "-", 10, "auto")]).await;
    {
        let mut map = s.namespaces.write().unwrap();
        map.get_mut("n").unwrap().tombstone(&key, 2000);
    }
    let r = gc_tick(&s, 100_000).await;
    assert_eq!(r.purged, 0);
    assert!(store.delete_calls.lock().unwrap().is_empty());
    assert!(s.namespaces.read().unwrap()["n"].objs.contains_key(&key));

    // Takeover quarantine suppresses deletes even in legacy mode.
    let store2 = Arc::new(RecordingStore {
        inner: MemoryStore::new(),
        delete_calls: std::sync::Mutex::new(Vec::new()),
    });
    let mut c2 = cfg(1_000_000);
    c2.grace_s = 60;
    c2.temp_ttl_s = 0;
    let s2 = KvcatState::new(c2, Some(store2.clone()));
    let key2 = ck("k1");
    seed(&s2, &[meta(&key2, "-", 10, "auto")]).await;
    {
        let mut map = s2.namespaces.write().unwrap();
        map.get_mut("n").unwrap().tombstone(&key2, 2000);
    }
    s2.start_takeover_quarantine(100_000);
    let r2 = gc_tick(&s2, 100_100).await;
    assert_eq!(r2.purged, 0);
    assert!(store2.delete_calls.lock().unwrap().is_empty());
    assert!(s2.namespaces.read().unwrap()["n"].objs.contains_key(&key2));
    // After quarantine expires (20 s) the purge proceeds.
    let r3 = gc_tick(&s2, 125_000).await;
    assert_eq!(r3.purged, 1);
    assert_eq!(store2.delete_calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn publish_during_inflight_delete_is_rejected() {
    let store = Arc::new(DelayedStore::new(80));
    let mut c = cfg(1_000_000);
    c.grace_s = 0;
    c.temp_ttl_s = 0;
    c.gc_max_purges_per_tick = 100;
    let st = Arc::new(KvcatState::new(c, Some(store.clone())));
    let key = ck("k1");
    seed(&st, &[meta(&key, "-", 10, "auto")]).await;
    {
        let mut map = st.namespaces.write().unwrap();
        map.get_mut("n").unwrap().tombstone(&key, 1000);
    }
    let st2 = st.clone();
    let handle = tokio::spawn(async move { gc_tick(&st2, 2000).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    // DELETE is in flight: the tombstone has a durable intent (deleting=true),
    // so a publish must be skipped rather than creating Present-with-missing.
    let (pubn, skip, _) = st.publish_with_seq("n", "i", &[meta(&key, "-", 10, "auto")], 2000);
    assert_eq!(pubn, 0);
    assert_eq!(skip, 1);
    let r = handle.await.unwrap();
    assert_eq!(r.purged, 1);
    let map = st.namespaces.read().unwrap();
    let obj = map["n"].objs.get(&key);
    assert!(obj.is_none(), "deleted key must not remain Present");
}

#[tokio::test]
async fn gc_delete_intent_persist_failure_blocks_delete() {
    struct FailMetaPutStore {
        inner: MemoryStore,
        delete_calls: std::sync::Mutex<Vec<(String, Vec<String>)>>,
    }
    #[async_trait::async_trait]
    impl ObjectStore for FailMetaPutStore {
        async fn get(
            &self,
            b: &str,
            k: &str,
        ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
            self.inner.get(b, k).await
        }
        async fn put(
            &self,
            b: &str,
            k: &str,
            body: &[u8],
            m: &BTreeMap<String, String>,
        ) -> Result<kvs3_common::s3::PutObjectResult, kvs3_common::s3::StoreError> {
            if b == "meta" {
                return Err(kvs3_common::s3::StoreError::Http(
                    "simulated meta put failure".into(),
                ));
            }
            self.inner.put(b, k, body, m).await
        }
        async fn head(
            &self,
            b: &str,
            k: &str,
        ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
            self.inner.head(b, k).await
        }
        async fn delete_objects(
            &self,
            b: &str,
            keys: &[String],
        ) -> Result<kvs3_common::s3::DeleteResult, kvs3_common::s3::StoreError> {
            self.delete_calls
                .lock()
                .unwrap()
                .push((b.to_string(), keys.to_vec()));
            self.inner.delete_objects(b, keys).await
        }
        async fn list(
            &self,
            b: &str,
            prefix: Option<&str>,
            max: Option<u32>,
            token: Option<&str>,
        ) -> Result<kvs3_common::s3::ListResult, kvs3_common::s3::StoreError> {
            self.inner.list(b, prefix, max, token).await
        }
    }
    let store = Arc::new(FailMetaPutStore {
        inner: MemoryStore::new(),
        delete_calls: std::sync::Mutex::new(Vec::new()),
    });
    let mut c = cfg(1_000_000);
    c.grace_s = 0;
    c.temp_ttl_s = 0;
    let s = KvcatState::new(c, Some(store.clone()));
    let key = ck("k1");
    seed(&s, &[meta(&key, "-", 10, "auto")]).await;
    {
        let mut map = s.namespaces.write().unwrap();
        map.get_mut("n").unwrap().tombstone(&key, 1000);
    }
    let r = gc_tick(&s, 2000).await;
    assert!(r.delete_errors > 0);
    assert!(store.delete_calls.lock().unwrap().is_empty());
    let map = s.namespaces.read().unwrap();
    let o = &map["n"].objs[&key];
    assert!(matches!(o.state, ObjState::Tomb { .. }));
    assert!(!o.deleting);
}

#[tokio::test]
async fn v2_gc_writes_del_intent_wal_before_delete() {
    let store = Arc::new(MemoryStore::new());
    let mut c = cfg(1_000_000);
    c.grace_s = 0;
    c.temp_ttl_s = 0;
    c.parsed_features.state_format = "v2".into();
    let s = KvcatState::new(c, Some(store.clone()));
    let key = ck("k1");
    seed(&s, &[meta(&key, "-", 10, "auto")]).await;
    {
        let mut map = s.namespaces.write().unwrap();
        map.get_mut("n").unwrap().tombstone(&key, 1000);
    }
    let r = gc_tick(&s, 2000).await;
    assert_eq!(r.purged, 1);
    // A v2 WAL segment carrying REC_DEL_INTENT must exist and decode.
    let st = &s;
    let res = st
        .store
        .as_ref()
        .unwrap()
        .list("meta", Some("kvcat-meta/kv/n/v2/wal/"), Some(100), None)
        .await
        .unwrap();
    assert_eq!(res.status, 200);
    let mut found = false;
    for e in res.keys {
        let body = store.get("meta", &e.key).await.unwrap().body;
        let (_, recs, _) = crate::persist2::codec::decode_wal_body(&body).unwrap();
        if recs
            .iter()
            .any(|x| x.kind == crate::persist2::wal::REC_DEL_INTENT)
        {
            found = true;
        }
    }
    assert!(found, "expected REC_DEL_INTENT in v2 WAL");
}

#[tokio::test]
async fn truncated_namespace_blocks_gc_deletes_until_operator_restore() {
    let store = Arc::new(RecordingStore {
        inner: MemoryStore::new(),
        delete_calls: std::sync::Mutex::new(Vec::new()),
    });
    let mut c = cfg(1_000_000);
    c.grace_s = 0;
    c.temp_ttl_s = 0;
    let s = KvcatState::new(c, Some(store.clone()));
    let key = ck("k1");
    seed(&s, &[meta(&key, "-", 10, "auto")]).await;
    {
        let mut map = s.namespaces.write().unwrap();
        let st = map.get_mut("n").unwrap();
        st.tombstone(&key, 1000);
        st.truncated = Some("wal_corrupt".into());
    }
    let r = gc_tick(&s, 2000).await;
    assert_eq!(r.purged, 0);
    assert!(store.delete_calls.lock().unwrap().is_empty());
    // Operator confirmation clears the marker; deletion can then proceed.
    s.namespaces
        .write()
        .unwrap()
        .get_mut("n")
        .unwrap()
        .truncated = None;
    let r2 = gc_tick(&s, 3000).await;
    assert_eq!(r2.purged, 1);
    assert_eq!(store.delete_calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn verify_generation_recheck_and_reporter_isolation() {
    // CS-03 T3: a stale verdict (generation changed while in flight) is dropped.
    let store = Arc::new(MemoryStore::new());
    let state = Arc::new(KvcatState::new(cfg(1_000_000), Some(store.clone())));
    let key = ck("gen");
    seed(&state, &[meta(&key, "-", 3, "auto")]).await;
    let obj = ck_obj("gen");
    store
        .put("kv", &obj, b"xyz", &BTreeMap::new())
        .await
        .unwrap();
    let mut rep = kvs3_common::proto::ReportRequest::default();
    rep.corrupt.push(kvs3_common::proto::AbsentReport {
        key: key.clone(),
        reason: "xxh3".into(),
    });
    state.report("n", &rep, 1000);
    {
        let mut map = state.namespaces.write().unwrap();
        map.get_mut("n").unwrap().objs.get_mut(&key).unwrap().gen += 1;
    }
    let (confirmed, rejected) = verify_pending_tombstones(&state, 1100).await;
    assert_eq!((confirmed, rejected), (0, 0));
    assert!(matches!(
        state.namespaces.read().unwrap()["n"].objs[&key].state,
        ObjState::Present
    ));

    // CS-03 T2: 20 rejected verdicts through the production verify path
    // isolate the reporter, and subsequent reports from it are ignored.
    let mut mac = kvs3_common::proto::ReportRequest {
        instance: "bad-reporter".into(),
        ..Default::default()
    };
    mac.corrupt.push(kvs3_common::proto::AbsentReport {
        key: key.clone(),
        reason: "mac".into(),
    });
    for i in 0..20u64 {
        state.report("n", &mac, 2000 + i);
        let (c, r) = verify_pending_tombstones(&state, 2000 + i).await;
        assert_eq!(c, 0);
        assert_eq!(r, 1);
    }
    assert!(state.reporter_isolated("bad-reporter", 3000));
    state.report("n", &mac, 3000);
    assert!(
        state.pending_verify.lock().unwrap().is_empty(),
        "isolated reporter reports must not be enqueued"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gc_tombstone_delta_never_follows_concurrent_publish_add() {
    // C083: temp-TTL tombstone state changes and their remove delta are in
    // the same write-lock scope. Racing publishes must never produce a
    // stale remove after a newer add for a Present key.
    let store = Arc::new(MemoryStore::new());
    let mut c = cfg(1_000_000);
    c.temp_ttl_s = 1;
    let s = Arc::new(KvcatState::new(c, Some(store)));
    let key = ck("t1");
    let mut tm = meta(&key, "-", 10, "auto");
    tm.durability = "temp".into();
    s.claim("n", "i", 60, std::slice::from_ref(&key), 0);
    assert_eq!(s.publish("n", "i", std::slice::from_ref(&tm), 1000).0, 1);
    *s.mock_usage_override.lock().unwrap() = Some(0.1);
    let s_pub = s.clone();
    let k2 = key.clone();
    let publisher = tokio::spawn(async move {
        for i in 0..64u64 {
            let mut m = meta(&k2, "-", 10, "auto");
            m.durability = "temp".into();
            let _ = s_pub.publish("n", "i", std::slice::from_ref(&m), 2_000 + i * 100);
            tokio::task::yield_now().await;
        }
    });
    let s_gc = s.clone();
    let gc = tokio::spawn(async move {
        for i in 0..64u64 {
            let _ = gc_tick(&s_gc, 2_000 + i * 100).await;
            tokio::task::yield_now().await;
        }
    });
    publisher.await.unwrap();
    gc.await.unwrap();
    let map = s.namespaces.read().unwrap();
    let st = &map["n"];
    let present = matches!(st.objs.get(&key).map(|o| &o.state), Some(ObjState::Present));
    let mut last_op_add = false;
    let mut seen = false;
    for d in &st.log {
        for a in &d.adds {
            if a.key == key {
                last_op_add = true;
                seen = true;
            }
        }
        for r in &d.removes {
            if r == &key {
                last_op_add = false;
                seen = true;
            }
        }
    }
    if seen {
        assert_eq!(
            present, last_op_add,
            "last delta op must match Present state (present={present}, last_add={last_op_add})"
        );
    }
}

#[tokio::test]
async fn c145_effective_capacity_uses_measured_statvfs_for_gc_and_dwpd() {
    let dir = std::env::temp_dir().join(format!("kvs3-cap-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut c = cfg(1);
    c.total_bytes = None;
    c.volumes = vec![dir.to_string_lossy().to_string()];
    let measured = dwpd::statvfs_total(&c).expect("temp dir statvfs");
    assert!(measured > 0);
    assert!(measured < c.total_capacity_bytes());
    let state = KvcatState::new(c.clone(), None);
    assert_eq!(
        crate::gc::effective_capacity_bytes(&state).await,
        measured,
        "total_bytes=None must use measured statvfs capacity"
    );
    // Configured total_bytes is capped by the measured capacity.
    let mut cap_small = c.clone();
    cap_small.total_bytes = Some(measured / 2);
    let state_small = KvcatState::new(cap_small, None);
    assert_eq!(
        crate::gc::effective_capacity_bytes(&state_small).await,
        measured / 2
    );
    let expected_w = measured as f64 * c.dwpd_budget * 0.7 / (1.25 * 86400.0);
    assert!((c.w_avg_for_capacity(measured) - expected_w).abs() < 1e-3);
    assert!(c.w_avg_for_capacity(measured) < c.w_avg());
    let _ = std::fs::remove_dir_all(&dir);
}
