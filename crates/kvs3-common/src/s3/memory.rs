use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use async_trait::async_trait;
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};

use super::{
    CallOpts, DeleteResult, GetObject, ListEntry, ListResult, ObjectStore, PutObjectResult,
    StoreError,
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StoredObject {
    pub body: Vec<u8>,
    #[serde(default)]
    pub meta: BTreeMap<String, String>,
    #[serde(default)]
    pub etag: String,
    #[serde(default)]
    pub seq: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct MemorySnapshot {
    /// (bucket, key, object)
    pub objects: Vec<(String, String, StoredObject)>,
    #[serde(default)]
    pub seq: u64,
}

#[derive(Debug, Clone)]
struct WriteRecord {
    bucket: String,
    key: String,
    prev: Option<StoredObject>,
}

#[derive(Default)]
struct MemoryState {
    objects: BTreeMap<(String, String), StoredObject>,
    seq: u64,
    writes: Vec<WriteRecord>,
}

pub fn md5_hex(data: &[u8]) -> String {
    hex::encode(Md5::digest(data))
}

/// In-process object store shared by unit tests and the mocks3 server.
#[derive(Default)]
pub struct MemoryStore {
    inner: Mutex<MemoryState>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&self) {
        let mut st = self.inner.lock().unwrap();
        *st = MemoryState::default();
    }

    pub fn put_sync(
        &self,
        bucket: &str,
        key: &str,
        body: Vec<u8>,
        meta: BTreeMap<String, String>,
    ) -> StoredObject {
        let mut st = self.inner.lock().unwrap();
        let map_key = (bucket.to_string(), key.to_string());
        let prev = st.objects.get(&map_key).cloned();
        st.seq += 1;
        let seq = st.seq;
        let obj = StoredObject {
            body,
            meta,
            etag: md5_hex(&[]),
            seq,
        };
        let obj = StoredObject {
            etag: md5_hex(&obj.body),
            ..obj
        };
        st.writes.push(WriteRecord {
            bucket: bucket.to_string(),
            key: key.to_string(),
            prev,
        });
        st.objects.insert(map_key, obj.clone());
        obj
    }

    pub fn get_sync(&self, bucket: &str, key: &str) -> Option<StoredObject> {
        self.inner
            .lock()
            .unwrap()
            .objects
            .get(&(bucket.to_string(), key.to_string()))
            .cloned()
    }

    pub fn delete_sync(&self, bucket: &str, keys: &[String]) -> Vec<String> {
        let mut st = self.inner.lock().unwrap();
        let mut deleted = Vec::new();
        for k in keys {
            if st
                .objects
                .remove(&(bucket.to_string(), k.clone()))
                .is_some()
            {
                deleted.push(k.clone());
            }
        }
        deleted
    }

    pub fn list_sync(
        &self,
        bucket: &str,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
    ) -> (Vec<(String, StoredObject)>, Option<String>) {
        let st = self.inner.lock().unwrap();
        let mut entries: Vec<(String, StoredObject)> = st
            .objects
            .iter()
            .filter(|((b, k), _)| b == bucket && k.starts_with(prefix))
            .filter(|((_, k), _)| start_after.map(|t| k.as_str() > t).unwrap_or(true))
            .map(|((_, k), v)| (k.clone(), v.clone()))
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let next = if entries.len() > max_keys {
            entries.truncate(max_keys);
            entries.last().map(|(k, _)| k.clone())
        } else {
            None
        };
        (entries, next)
    }

    pub fn all_keys(&self, bucket: &str) -> Vec<String> {
        let st = self.inner.lock().unwrap();
        st.objects
            .keys()
            .filter(|(b, _)| b == bucket)
            .map(|(_, k)| k.clone())
            .collect()
    }

    pub fn snapshot(&self) -> MemorySnapshot {
        let st = self.inner.lock().unwrap();
        MemorySnapshot {
            objects: st
                .objects
                .iter()
                .map(|((b, k), v)| (b.clone(), k.clone(), v.clone()))
                .collect(),
            seq: st.seq,
        }
    }

    pub fn import_snapshot(&self, snap: &MemorySnapshot) {
        let mut st = self.inner.lock().unwrap();
        st.objects.clear();
        st.writes.clear();
        st.seq = snap.seq;
        for (b, k, v) in &snap.objects {
            st.objects.insert((b.clone(), k.clone()), v.clone());
            if v.seq > st.seq {
                st.seq = v.seq;
            }
        }
    }

    /// Drop the most recent N writes, restoring previous values where applicable.
    pub fn crash_lose_last(&self, n: usize) -> usize {
        let mut st = self.inner.lock().unwrap();
        let mut lost = 0;
        for _ in 0..n {
            let Some(rec) = st.writes.pop() else { break };
            let map_key = (rec.bucket, rec.key);
            match rec.prev {
                Some(prev) => {
                    st.objects.insert(map_key, prev);
                }
                None => {
                    st.objects.remove(&map_key);
                }
            }
            lost += 1;
        }
        lost
    }

    pub fn write_count(&self) -> usize {
        self.inner.lock().unwrap().writes.len()
    }

    pub fn total_load(&self) -> usize {
        self.inner
            .lock()
            .unwrap()
            .objects
            .values()
            .map(|o| o.body.len())
            .sum()
    }
}

fn headers_from_obj(obj: &StoredObject) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    headers.insert("content-length".into(), obj.body.len().to_string());
    headers.insert("etag".into(), format!("\"{}\"", obj.etag));
    headers.insert("content-type".into(), "application/octet-stream".into());
    for (k, v) in &obj.meta {
        headers.insert(format!("x-amz-meta-{k}"), v.clone());
    }
    headers
}

#[async_trait]
impl ObjectStore for MemoryStore {
    async fn get(&self, bucket: &str, key: &str) -> Result<GetObject, StoreError> {
        self.get_opts(bucket, key, &CallOpts::default()).await
    }

    async fn get_opts(
        &self,
        bucket: &str,
        key: &str,
        opts: &CallOpts,
    ) -> Result<GetObject, StoreError> {
        match self.get_sync(bucket, key) {
            Some(obj) => {
                if obj.body.len() > opts.max_body {
                    return Err(StoreError::TooLarge(obj.body.len()));
                }
                Ok(GetObject {
                    status: 200,
                    headers: headers_from_obj(&obj),
                    body: obj.body,
                    chunked: false,
                })
            }
            None => Ok(GetObject {
                status: 404,
                headers: BTreeMap::new(),
                body: b"<Error><Code>NoSuchKey</Code><Message>The specified key does not exist.</Message></Error>".to_vec(),
                chunked: false,
            }),
        }
    }

    async fn put(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
    ) -> Result<PutObjectResult, StoreError> {
        self.put_opts(bucket, key, body, meta, &CallOpts::default())
            .await
    }

    async fn put_opts(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
        opts: &CallOpts,
    ) -> Result<PutObjectResult, StoreError> {
        if body.len() > opts.max_body {
            return Err(StoreError::TooLarge(body.len()));
        }
        let obj = self.put_sync(bucket, key, body.to_vec(), meta.clone());
        Ok(PutObjectResult {
            status: 200,
            etag: Some(format!("\"{}\"", obj.etag)),
        })
    }

    async fn put_conditional(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
        if_match: Option<&str>,
    ) -> Result<PutObjectResult, StoreError> {
        if let Some(expected) = if_match {
            let current = self
                .get_sync(bucket, key)
                .map(|o| format!("\"{}\"", o.etag));
            if current.as_deref() != Some(expected) {
                return Ok(PutObjectResult {
                    status: 412,
                    etag: current,
                });
            }
        }
        self.put(bucket, key, body, meta).await
    }

    async fn head(&self, bucket: &str, key: &str) -> Result<GetObject, StoreError> {
        match self.get_sync(bucket, key) {
            Some(obj) => Ok(GetObject {
                status: 200,
                headers: headers_from_obj(&obj),
                body: Vec::new(),
                chunked: false,
            }),
            None => Ok(GetObject {
                status: 404,
                headers: BTreeMap::new(),
                body: Vec::new(),
                chunked: false,
            }),
        }
    }

    async fn delete_objects(
        &self,
        bucket: &str,
        keys: &[String],
    ) -> Result<DeleteResult, StoreError> {
        // S3 reports every requested key in Deleted even when it was absent,
        // so retries of a delete can always be judged as completed (CP-01).
        let _ = self.delete_sync(bucket, keys);
        Ok(DeleteResult {
            status: 200,
            deleted: keys.to_vec(),
            errors: vec![],
        })
    }

    async fn list(
        &self,
        bucket: &str,
        prefix: Option<&str>,
        max_keys: Option<u32>,
        continuation_token: Option<&str>,
    ) -> Result<ListResult, StoreError> {
        let max = max_keys.unwrap_or(1000) as usize;
        let (entries, next) = self.list_sync(bucket, prefix.unwrap_or(""), continuation_token, max);
        Ok(ListResult {
            status: 200,
            keys: entries
                .into_iter()
                .map(|(key, o)| ListEntry {
                    key,
                    size: o.body.len() as u64,
                    etag: o.etag,
                    last_modified: None,
                })
                .collect(),
            next_token: next,
        })
    }
}

/// Shared in-memory kvcat-like helpers for tests (key -> bytes).
#[derive(Default)]
pub struct SimpleMap(pub HashMap<String, Vec<u8>>);

#[cfg(test)]
mod tests {
    use super::*;

    fn meta() -> BTreeMap<String, String> {
        let mut m = BTreeMap::new();
        m.insert("kv-ns".into(), "ns1".into());
        m
    }

    #[tokio::test]
    async fn put_get_head_delete() {
        let s = MemoryStore::new();
        let put = s.put("b", "kv/x", b"hello", &meta()).await.unwrap();
        assert_eq!(put.status, 200);
        assert!(put.etag.unwrap().starts_with('"'));
        let g = s.get("b", "kv/x").await.unwrap();
        assert_eq!(g.status, 200);
        assert_eq!(g.body, b"hello");
        assert_eq!(g.headers.get("x-amz-meta-kv-ns").unwrap(), "ns1");
        assert_eq!(g.headers.get("content-length").unwrap(), "5");
        let h = s.head("b", "kv/x").await.unwrap();
        assert_eq!(h.status, 200);
        assert!(h.body.is_empty());
        assert_eq!(h.headers.get("content-length").unwrap(), "5");
        let miss = s.get("b", "kv/none").await.unwrap();
        assert_eq!(miss.status, 404);
        assert_eq!(s.head("b", "kv/none").await.unwrap().status, 404);
        let d = s
            .delete_objects("b", &["kv/x".into(), "kv/none".into()])
            .await
            .unwrap();
        // S3-compatible: every requested key is reported as Deleted.
        assert_eq!(d.deleted, vec!["kv/x".to_string(), "kv/none".to_string()]);
        assert_eq!(s.get_sync("b", "kv/x"), None);
    }

    #[tokio::test]
    async fn list_prefix_and_pagination() {
        let s = MemoryStore::new();
        for k in ["kv/a", "kv/b", "kv/c", "other/x"] {
            s.put("b", k, k.as_bytes(), &BTreeMap::new()).await.unwrap();
        }
        let r = s.list("b", Some("kv/"), Some(2), None).await.unwrap();
        assert_eq!(r.keys.len(), 2);
        assert_eq!(r.keys[0].key, "kv/a");
        assert_eq!(r.keys[0].size, 4);
        assert_eq!(r.next_token.as_deref(), Some("kv/b"));
        let r2 = s
            .list("b", Some("kv/"), Some(2), r.next_token.as_deref())
            .await
            .unwrap();
        assert_eq!(r2.keys.len(), 1);
        assert_eq!(r2.keys[0].key, "kv/c");
        assert!(r2.next_token.is_none());
        let r3 = s.list("b", None, None, None).await.unwrap();
        assert_eq!(r3.keys.len(), 4);
        assert_eq!(s.all_keys("b").len(), 4);
        assert!(s.all_keys("missing").is_empty());
    }

    #[tokio::test]
    async fn snapshot_crash_and_import() {
        let s = MemoryStore::new();
        s.put("b", "k1", b"1", &BTreeMap::new()).await.unwrap();
        s.put("b", "k2", b"2", &BTreeMap::new()).await.unwrap();
        s.put("b", "k1", b"11", &BTreeMap::new()).await.unwrap();
        assert_eq!(s.write_count(), 3);
        let lost = s.crash_lose_last(1);
        assert_eq!(lost, 1);
        assert_eq!(s.get_sync("b", "k1").unwrap().body, b"1");
        let lost = s.crash_lose_last(5);
        assert_eq!(lost, 2);
        assert!(s.get_sync("b", "k2").is_none());
        assert_eq!(s.crash_lose_last(1), 0);

        s.put("b", "k3", b"3", &meta()).await.unwrap();
        let snap = s.snapshot();
        assert_eq!(snap.objects.len(), 1);
        let t = MemoryStore::new();
        t.import_snapshot(&snap);
        assert_eq!(t.get_sync("b", "k3").unwrap().body, b"3");
        assert_eq!(t.get_sync("b", "k3").unwrap().meta, meta());
        assert_eq!(t.total_load(), 1);
        t.clear();
        assert_eq!(t.total_load(), 0);
    }

    #[test]
    fn md5_known() {
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
    }

    #[test]
    fn simple_map_default() {
        let m = SimpleMap::default();
        assert!(m.0.is_empty());
    }
    #[tokio::test]
    async fn conditional_put_honors_if_match() {
        let s = MemoryStore::new();
        let first = s.put("b", "k", b"1", &BTreeMap::new()).await.unwrap();
        assert_eq!(first.status, 200);
        let etag = first.etag.unwrap();
        let stale = s
            .put_conditional("b", "k", b"2", &BTreeMap::new(), Some("\"bogus\""))
            .await
            .unwrap();
        assert_eq!(stale.status, 412);
        assert_eq!(s.get_sync("b", "k").unwrap().body, b"1");
        let ok = s
            .put_conditional("b", "k", b"2", &BTreeMap::new(), Some(&etag))
            .await
            .unwrap();
        assert_eq!(ok.status, 200);
        assert_eq!(s.get_sync("b", "k").unwrap().body, b"2");
    }
}
