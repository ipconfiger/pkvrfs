use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use kvs3_common::ns::Descriptor;
use kvs3_common::proto::{Delta, Snapshot};
use kvs3_common::s3::{GetObject, ListResult, ObjectStore, StoreError};
use serde::Serialize;

use crate::state::{real_now_ms, Claim, Frontier, KvcatState, NsState, Obj};

pub fn snap_key(bucket: &str, ns: &str) -> String {
    format!("kvcat-meta/{bucket}/{ns}/snap-latest")
}

pub fn state_key(bucket: &str, ns: &str) -> String {
    format!("kvcat-meta/{bucket}/{ns}/state-latest.zst")
}

pub fn legacy_snap_key(ns: &str) -> String {
    format!("kvcat-meta/{ns}/snap-latest")
}

pub fn legacy_state_key(ns: &str) -> String {
    format!("kvcat-meta/{ns}/state-latest.zst")
}

async fn timed_get(
    state: &KvcatState,
    store: &Arc<dyn ObjectStore>,
    bucket: &str,
    key: &str,
) -> Result<GetObject, StoreError> {
    state.s3_timeout(store.get(bucket, key)).await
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
struct PersistedNsState {
    objs: HashMap<String, Obj>,
    child_count: HashMap<String, u32>,
    claims: HashMap<String, Claim>,
    frontier: HashMap<String, Frontier>,
    log: VecDeque<Delta>,
    descriptor: Option<Descriptor>,
    snapshot: Option<Snapshot>,
    seq: u64,
    last_snapshot_adds: u64,
    read_enabled: bool,
    write_enabled: bool,
    last_active_ms: u64,
}

impl PersistedNsState {
    fn from_ns(st: &NsState) -> Self {
        Self {
            objs: st.objs.clone(),
            child_count: st.child_count.clone(),
            claims: st.claims.clone(),
            frontier: st.frontier.clone(),
            log: st.log.clone(),
            descriptor: st.descriptor.clone(),
            // Lazily generated snapshots are not duplicated into state JSON;
            // load_state can rebuild the filter from present keys when needed.
            snapshot: st.snapshot.clone(),
            seq: st.seq,
            last_snapshot_adds: st.last_snapshot_adds,
            read_enabled: st.read_enabled,
            write_enabled: st.write_enabled,
            last_active_ms: st.last_active_ms,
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
    let resp = state
        .s3_timeout(store.put(
            &state.cfg.kvcat_meta_bucket,
            &snap_key(&state.cfg.s3_bucket, ns),
            &body,
            &Default::default(),
        ))
        .await
        .map_err(|e| e.to_string())?;
    if resp.status != 200 {
        return Err(format!("snapshot put status {}", resp.status));
    }
    state.mark_snapshot_persisted(ns, built_seq);
    Ok(())
}

pub async fn persist_state(state: &KvcatState, ns: &str) -> Result<(), String> {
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
    // Stream JSON directly into the zstd encoder to avoid a large
    // uncompressed serde_json Vec intermediate buffer.
    let mut enc = zstd::stream::Encoder::new(Vec::new(), 3).map_err(|e| e.to_string())?;
    serde_json::to_writer(&mut enc, &view).map_err(|e| e.to_string())?;
    let compressed = enc.finish().map_err(|e| e.to_string())?;
    let resp = state
        .s3_timeout(store.put(
            &state.cfg.kvcat_meta_bucket,
            &state_key(&state.cfg.s3_bucket, ns),
            &compressed,
            &Default::default(),
        ))
        .await
        .map_err(|e| e.to_string())?;
    if resp.status != 200 {
        return Err(format!("state put status {}", resp.status));
    }
    state.mark_state_persisted_with_generation(ns, seq, dirty_gen);
    Ok(())
}

pub async fn persist_all(state: &KvcatState, now_ms: u64) -> Vec<String> {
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
        if let Err(e) = persist_state(state, &ns).await {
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

pub async fn load_state_at(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    key: &str,
) -> Option<NsState> {
    let resp = tokio::time::timeout(Duration::from_secs(10), store.get(meta_bucket, key))
        .await
        .ok()?
        .ok()?;
    if resp.status != 200 {
        return None;
    }
    let raw = zstd::stream::decode_all(resp.body.as_slice()).ok()?;
    let mut ns_state: NsState = serde_json::from_slice(&raw).ok()?;
    ns_state.ensure_filter();
    ns_state.rebuild_indexes();
    Some(ns_state)
}

pub async fn load_state(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    bucket: &str,
    ns: &str,
) -> Option<NsState> {
    let primary = load_state_at(store, meta_bucket, &state_key(bucket, ns)).await;
    if primary.is_some() {
        return primary;
    }
    load_state_at(store, meta_bucket, &legacy_state_key(ns)).await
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
        let primary_resp =
            match timed_get(state, &store, &state.cfg.kvcat_meta_bucket, &primary_key).await {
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
            match timed_get(state, &store, &state.cfg.kvcat_meta_bucket, &key).await {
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
        let raw = match zstd::stream::decode_all(resp.body.as_slice()) {
            Ok(r) => r,
            Err(e) => {
                let msg = format!("state decode {ns}: {e}");
                state.mark_ns_failed(&ns, &msg);
                errors.push(msg);
                continue;
            }
        };
        let mut ns_state: NsState = match serde_json::from_slice(&raw) {
            Ok(s) => s,
            Err(e) => {
                let msg = format!("state parse {ns}: {e}");
                state.mark_ns_failed(&ns, &msg);
                errors.push(msg);
                continue;
            }
        };
        ns_state.ensure_filter();
        ns_state.set_log_capacity(state.cfg.delta_log_capacity);
        ns_state.rebuild_indexes();
        if ns_state.last_active_ms == 0 {
            ns_state.last_active_ms = real_now_ms();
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
        // Both files were persisted at this seq: avoid rewriting them until a
        // delta advances the namespace.
        state.mark_loaded_persisted(&ns, loaded_seq);
        state.clear_ns_failed(&ns);
        loaded += 1;
    }
    if errors.is_empty() {
        Ok(loaded)
    } else {
        Err(errors.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvs3_common::ns::Descriptor;
    use kvs3_common::proto::ObjMeta;
    use kvs3_common::s3::memory::MemoryStore;
    use serde_json::json;

    use crate::config::Config;

    fn cfg() -> Config {
        Config {
            s3_endpoint: "http://127.0.0.1:9100".into(),
            s3_bucket: "kv".into(),
            kvcat_meta_bucket: "meta".into(),
            ..Default::default()
        }
    }

    fn meta(key: &str) -> ObjMeta {
        ObjMeta {
            key: key.into(),
            len: 10,
            pos: 1,
            parent: "-".into(),
            class: "auto".into(),
            xxh3: "ab".into(),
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
}
