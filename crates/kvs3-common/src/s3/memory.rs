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

    /// Atomic conditional put used by `put_if_match` / `put_if_absent`.
    pub fn put_sync_if(
        &self,
        bucket: &str,
        key: &str,
        body: Vec<u8>,
        meta: BTreeMap<String, String>,
        if_match: Option<&str>,
        if_absent: bool,
    ) -> Result<super::CondPut, StoreError> {
        let mut st = self.inner.lock().unwrap();
        let map_key = (bucket.to_string(), key.to_string());
        let current = st.objects.get(&map_key).cloned();
        if if_absent && current.is_some() {
            return Ok(super::CondPut::Conflict);
        }
        if let Some(expected) = if_match {
            match &current {
                None => return Ok(super::CondPut::Missing),
                Some(o) if format!("\"{}\"", o.etag) != expected => {
                    return Ok(super::CondPut::Conflict)
                }
                Some(_) => {}
            }
        }
        st.seq += 1;
        let seq = st.seq;
        let etag = md5_hex(&body);
        let obj = StoredObject {
            body,
            meta,
            etag: etag.clone(),
            seq,
        };
        st.writes.push(WriteRecord {
            bucket: bucket.to_string(),
            key: key.to_string(),
            prev: current,
        });
        st.objects.insert(map_key, obj);
        Ok(super::CondPut::Written {
            etag: format!("\"{}\"", etag),
        })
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
        // Atomic check-and-write under the store mutex (never check-then-write).
        match self.put_sync_if(bucket, key, body.to_vec(), meta.clone(), if_match, false)? {
            super::CondPut::Written { etag } => Ok(PutObjectResult {
                status: 200,
                etag: Some(etag),
            }),
            super::CondPut::Conflict | super::CondPut::Missing => {
                let current = self
                    .get_sync(bucket, key)
                    .map(|o| format!("\"{}\"", o.etag));
                Ok(PutObjectResult {
                    status: 412,
                    etag: current,
                })
            }
        }
    }

    async fn put_if_match(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
        etag: &str,
        opts: &CallOpts,
    ) -> Result<super::CondPut, StoreError> {
        if body.len() > opts.max_body {
            return Err(StoreError::TooLarge(body.len()));
        }
        self.put_sync_if(bucket, key, body.to_vec(), meta.clone(), Some(etag), false)
    }

    async fn put_if_absent(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
        opts: &CallOpts,
    ) -> Result<super::CondPut, StoreError> {
        if body.len() > opts.max_body {
            return Err(StoreError::TooLarge(body.len()));
        }
        self.put_sync_if(bucket, key, body.to_vec(), meta.clone(), None, true)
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

    async fn delete_objects_opts(
        &self,
        bucket: &str,
        keys: &[String],
        opts: &CallOpts,
    ) -> Result<DeleteResult, StoreError> {
        if let Some((signed_at, valid_s)) = opts.sign_window {
            let now = super::sigv4::epoch_now();
            if now > signed_at.saturating_add(valid_s as u64) {
                return Ok(DeleteResult {
                    status: 403,
                    deleted: vec![],
                    errors: vec![],
                });
            }
        }
        self.delete_objects(bucket, keys).await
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
#[path = "../tests/s3_memory.rs"]
mod tests;
