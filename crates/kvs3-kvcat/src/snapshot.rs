use std::sync::Arc;

use kvs3_common::s3::ObjectStore;

use crate::state::{KvcatState, NsState};

pub fn snap_key(ns: &str) -> String {
    format!("kvcat-meta/{ns}/snap-latest")
}

pub fn state_key(ns: &str) -> String {
    format!("kvcat-meta/{ns}/state-latest.zst")
}

pub async fn persist_snapshot(state: &KvcatState, ns: &str, now_ms: u64) -> Result<(), String> {
    let store = state.store.clone().ok_or("no object store")?;
    let snap = state.snapshot(ns, now_ms);
    let body = serde_json::to_vec(&snap).map_err(|e| e.to_string())?;
    let resp = store
        .put(
            &state.cfg.kvcat_meta_bucket,
            &snap_key(ns),
            &body,
            &Default::default(),
        )
        .await
        .map_err(|e| e.to_string())?;
    if resp.status != 200 {
        return Err(format!("snapshot put status {}", resp.status));
    }
    Ok(())
}

pub async fn persist_state(state: &KvcatState, ns: &str) -> Result<(), String> {
    let store = state.store.clone().ok_or("no object store")?;
    let ns_state = {
        let map = state.namespaces.read().unwrap();
        map.get(ns)
            .cloned()
            .ok_or_else(|| format!("unknown ns {ns}"))?
    };
    let raw = serde_json::to_vec(&ns_state).map_err(|e| e.to_string())?;
    let compressed = zstd::stream::encode_all(raw.as_slice(), 3).map_err(|e| e.to_string())?;
    let resp = store
        .put(
            &state.cfg.kvcat_meta_bucket,
            &state_key(ns),
            &compressed,
            &Default::default(),
        )
        .await
        .map_err(|e| e.to_string())?;
    if resp.status != 200 {
        return Err(format!("state put status {}", resp.status));
    }
    Ok(())
}

pub async fn persist_all(state: &KvcatState, now_ms: u64) -> Vec<String> {
    let namespaces: Vec<String> = state.namespaces.read().unwrap().keys().cloned().collect();
    let mut errors = Vec::new();
    for ns in namespaces {
        if let Err(e) = persist_snapshot(state, &ns, now_ms).await {
            errors.push(format!("snapshot {ns}: {e}"));
        }
        if let Err(e) = persist_state(state, &ns).await {
            errors.push(format!("state {ns}: {e}"));
        }
    }
    errors
}

pub async fn load_state(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    ns: &str,
) -> Option<NsState> {
    let resp = store.get(meta_bucket, &state_key(ns)).await.ok()?;
    if resp.status != 200 {
        return None;
    }
    let raw = zstd::stream::decode_all(resp.body.as_slice()).ok()?;
    let mut ns_state: NsState = serde_json::from_slice(&raw).ok()?;
    ns_state.ensure_filter();
    Some(ns_state)
}

pub async fn list_persisted_namespaces(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut token: Option<String> = None;
    loop {
        let res = match store
            .list(
                meta_bucket,
                Some("kvcat-meta/"),
                Some(1000),
                token.as_deref(),
            )
            .await
        {
            Ok(r) if r.status == 200 => r,
            _ => break,
        };
        for e in res.keys {
            if let Some(rest) = e.key.strip_prefix("kvcat-meta/") {
                if let Some(ns) = rest.strip_suffix("/state-latest.zst") {
                    if !ns.is_empty() && !out.contains(&ns.to_string()) {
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
    out.sort();
    out
}

/// Load persisted state into the live state for every namespace found in kvcat-meta.
pub async fn load_all_persisted(state: &Arc<KvcatState>) -> usize {
    let Some(store) = state.store.clone() else {
        return 0;
    };
    let namespaces = list_persisted_namespaces(&store, &state.cfg.kvcat_meta_bucket).await;
    let mut loaded = 0;
    for ns in namespaces {
        if let Some(ns_state) = load_state(&store, &state.cfg.kvcat_meta_bucket, &ns).await {
            state.namespaces.write().unwrap().insert(ns, ns_state);
            loaded += 1;
        }
    }
    loaded
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvs3_common::proto::ObjMeta;
    use kvs3_common::s3::memory::MemoryStore;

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
            .get_sync("meta", "kvcat-meta/ns1/snap-latest")
            .unwrap();
        let snap: kvs3_common::proto::Snapshot = serde_json::from_slice(&snap_obj.body).unwrap();
        assert_eq!(snap.keys, 1);
        // Load into fresh state.
        let state2 = Arc::new(KvcatState::new(cfg(), Some(store.clone())));
        let loaded = load_all_persisted(&state2).await;
        assert_eq!(loaded, 1);
        {
            let map = state2.namespaces.read().unwrap();
            let ns = map.get("ns1").unwrap();
            assert!(ns.objs.contains_key("k1"));
            assert!(ns.filter.is_some());
            assert!(ns.filter.as_ref().unwrap().contains(b"k1"));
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
        let list = list_persisted_namespaces(&store_dyn, "meta").await;
        assert_eq!(list, vec!["ns1".to_string(), "other".to_string()]);
        // Corrupt zstd yields None.
        assert!(load_state(&store_dyn, "meta", "other").await.is_none());
        assert!(load_state(&store_dyn, "meta", "missing").await.is_none());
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
}
