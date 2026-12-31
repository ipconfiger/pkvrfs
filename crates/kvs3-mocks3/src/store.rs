use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use kvs3_common::s3::memory::{MemorySnapshot, MemoryStore, StoredObject};
use serde::Serialize;

use crate::faults::FaultEngine;
use crate::persist;

#[derive(Debug, Default)]
struct StatsInner {
    count: HashMap<String, u64>,
    bytes: HashMap<String, u64>,
    errors: HashMap<String, u64>,
    inflight: HashMap<String, i64>,
    latencies_ms: HashMap<String, Vec<f64>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OpStat {
    pub count: u64,
    pub bytes: u64,
    pub errors: u64,
    pub inflight: i64,
    pub avg_ms: f64,
    pub p50_ms: f64,
    pub p99_ms: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct StatsSnapshot {
    pub ops: BTreeMap<String, OpStat>,
}

#[derive(Default)]
pub struct Stats {
    inner: Mutex<StatsInner>,
}

impl Stats {
    pub fn begin(&self, op: &str) -> InflightGuard<'_> {
        {
            let mut inner = self.inner.lock().unwrap();
            *inner.inflight.entry(op.to_string()).or_insert(0) += 1;
        }
        InflightGuard {
            stats: Some(self),
            op: op.to_string(),
            start: Instant::now(),
            bytes: 0,
            error: false,
        }
    }

    pub fn finish(&self, op: &str, bytes: u64, ms: f64, error: bool) {
        let mut inner = self.inner.lock().unwrap();
        *inner.count.entry(op.to_string()).or_insert(0) += 1;
        *inner.bytes.entry(op.to_string()).or_insert(0) += bytes;
        if error {
            *inner.errors.entry(op.to_string()).or_insert(0) += 1;
        }
        inner
            .latencies_ms
            .entry(op.to_string())
            .or_default()
            .push(ms);
    }

    fn end_inflight(&self, op: &str) {
        let mut inner = self.inner.lock().unwrap();
        let e = inner.inflight.entry(op.to_string()).or_insert(0);
        *e -= 1;
    }

    pub fn reset(&self) {
        let mut inner = self.inner.lock().unwrap();
        *inner = StatsInner::default();
    }

    pub fn snapshot(&self) -> StatsSnapshot {
        let inner = self.inner.lock().unwrap();
        let mut ops = BTreeMap::new();
        for (op, count) in &inner.count {
            let mut lat = inner.latencies_ms.get(op).cloned().unwrap_or_default();
            lat.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let avg = if lat.is_empty() {
                0.0
            } else {
                lat.iter().sum::<f64>() / lat.len() as f64
            };
            let pct = |p: f64| -> f64 {
                if lat.is_empty() {
                    return 0.0;
                }
                let idx = ((lat.len() as f64 - 1.0) * p).ceil() as usize;
                lat[idx.min(lat.len() - 1)]
            };
            ops.insert(
                op.clone(),
                OpStat {
                    count: *count,
                    bytes: *inner.bytes.get(op).unwrap_or(&0),
                    errors: *inner.errors.get(op).unwrap_or(&0),
                    inflight: *inner.inflight.get(op).unwrap_or(&0),
                    avg_ms: avg,
                    p50_ms: pct(0.5),
                    p99_ms: pct(0.99),
                },
            );
        }
        for (op, inflight) in &inner.inflight {
            if !ops.contains_key(op) && *inflight != 0 {
                ops.insert(
                    op.clone(),
                    OpStat {
                        count: 0,
                        bytes: 0,
                        errors: 0,
                        inflight: *inflight,
                        avg_ms: 0.0,
                        p50_ms: 0.0,
                        p99_ms: 0.0,
                    },
                );
            }
        }
        StatsSnapshot { ops }
    }
}

pub struct InflightGuard<'a> {
    stats: Option<&'a Stats>,
    op: String,
    start: Instant,
    pub bytes: u64,
    pub error: bool,
}

impl<'a> InflightGuard<'a> {
    pub fn finish(mut self) {
        let ms = self.start.elapsed().as_secs_f64() * 1000.0;
        if let Some(st) = self.stats.take() {
            st.finish(&self.op, self.bytes, ms, self.error);
            st.end_inflight(&self.op);
        }
    }
}

impl<'a> Drop for InflightGuard<'a> {
    fn drop(&mut self) {
        if let Some(st) = self.stats.take() {
            st.end_inflight(&self.op);
        }
    }
}

#[derive(Debug, Clone)]
pub struct Upload {
    pub bucket: String,
    pub key: String,
    pub meta: BTreeMap<String, String>,
    pub parts: BTreeMap<u32, Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListMeta {
    pub key: String,
    pub size: u64,
    pub etag: String,
    pub last_modified_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListPage {
    pub entries: Vec<ListMeta>,
    pub common_prefixes: Vec<String>,
    pub next: Option<String>,
}

struct SideObject {
    obj: Arc<StoredObject>,
    last_modified_ms: u64,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Failure modes for conditional writes (RustFS 1.1.0 semantics).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CondFail {
    NoSuchKey,
    Precondition,
}

pub struct MockStore {
    pub memory: Arc<MemoryStore>,
    pub data_dir: Option<PathBuf>,
    pub usage_ratio: Mutex<f64>,
    pub write_bytes: Mutex<Vec<u64>>,
    pub stats: Stats,
    pub faults: Arc<FaultEngine>,
    /// Serialises all writes so conditional writes are atomic within mocks3.
    cond_lock: Mutex<()>,
    /// Serialises snapshot+write persistence so concurrent saves cannot
    /// overwrite newer state with an older snapshot or share temp files.
    persist_lock: Mutex<()>,
    buckets: Mutex<BTreeSet<String>>,
    /// Cheap-handle mirror of the memory store: GET/LIST clone only the Arc
    /// metadata (never the body), and carry per-object LastModified.
    objects: Mutex<BTreeMap<(String, String), SideObject>>,
    pub strict_buckets: bool,
    pub uploads: Mutex<HashMap<String, Upload>>,
    upload_seq: Mutex<u64>,
}

pub fn etag_matches(want: &str, etag: &str) -> bool {
    let want = want.trim().trim_matches('&').trim();
    if want == "*" {
        return true;
    }
    want.split(',').any(|part| {
        let part = part.trim().trim_matches('"').trim_matches('\"');
        part == etag || part == format!("\"{etag}\"")
    })
}

impl MockStore {
    pub fn new(data_dir: Option<PathBuf>, faults: Arc<FaultEngine>) -> Self {
        Self::with_strict(data_dir, faults, false)
    }

    pub fn with_strict(
        data_dir: Option<PathBuf>,
        faults: Arc<FaultEngine>,
        strict_buckets: bool,
    ) -> Self {
        let store = Self {
            memory: Arc::new(MemoryStore::new()),
            data_dir,
            usage_ratio: Mutex::new(0.0),
            write_bytes: Mutex::new(vec![0; 20]),
            stats: Stats::default(),
            faults,
            cond_lock: Mutex::new(()),
            persist_lock: Mutex::new(()),
            buckets: Mutex::new(BTreeSet::new()),
            objects: Mutex::new(BTreeMap::new()),
            strict_buckets,
            uploads: Mutex::new(HashMap::new()),
            upload_seq: Mutex::new(0),
        };
        if let Some(dir) = &store.data_dir {
            let saved_buckets = persist::load_buckets(dir);
            if let Some((snap, mut times)) = persist::load_snapshot_with_times(dir) {
                store.memory.import_snapshot(&snap);
                let mut buckets: BTreeSet<String> =
                    saved_buckets.unwrap_or_default().into_iter().collect();
                let now = now_ms();
                let mut side = BTreeMap::new();
                for (b, k, o) in snap.objects {
                    buckets.insert(b.clone());
                    let ts = times.remove(&(b.clone(), k.clone())).unwrap_or(now);
                    side.insert(
                        (b, k),
                        SideObject {
                            obj: Arc::new(o),
                            last_modified_ms: ts,
                        },
                    );
                }
                *store.buckets.lock().unwrap() = buckets;
                *store.objects.lock().unwrap() = side;
            } else if let Some(saved) = saved_buckets {
                *store.buckets.lock().unwrap() = saved.into_iter().collect();
            }
        }
        store
    }

    pub fn create_bucket(&self, bucket: &str) {
        let _guard = self.cond_lock.lock().unwrap();
        self.buckets.lock().unwrap().insert(bucket.to_string());
        self.save();
    }

    pub fn bucket_exists(&self, bucket: &str) -> bool {
        !self.strict_buckets || self.buckets.lock().unwrap().contains(bucket)
    }

    pub fn buckets(&self) -> Vec<String> {
        self.buckets.lock().unwrap().iter().cloned().collect()
    }

    pub fn new_upload_id(&self) -> String {
        let mut seq = self.upload_seq.lock().unwrap();
        *seq += 1;
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        format!("{:016x}{:08x}", t, *seq)
    }

    pub fn save(&self) {
        if let Some(dir) = &self.data_dir {
            let _guard = self.persist_lock.lock().unwrap();
            let snap = self.memory.snapshot();
            let times: persist::ObjectTimes = self
                .objects
                .lock()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.last_modified_ms))
                .collect();
            let buckets = self.buckets.lock().unwrap().clone();
            let _ = persist::save_snapshot_with_times(dir, &snap, &times);
            let _ = persist::save_buckets(dir, &buckets);
        }
    }

    pub fn put(
        &self,
        bucket: &str,
        key: &str,
        body: Vec<u8>,
        meta: BTreeMap<String, String>,
    ) -> Arc<StoredObject> {
        let _guard = self.cond_lock.lock().unwrap();
        if !self.strict_buckets {
            self.buckets.lock().unwrap().insert(bucket.to_string());
        }
        let obj = Arc::new(self.memory.put_sync(bucket, key, body, meta));
        self.objects.lock().unwrap().insert(
            (bucket.to_string(), key.to_string()),
            SideObject {
                obj: obj.clone(),
                last_modified_ms: now_ms(),
            },
        );
        self.save();
        obj
    }

    /// Atomic conditional write. `if_none_match` must already be validated
    /// as `*` by the HTTP layer (RustFS returns 501 for other values).
    pub fn put_cond(
        &self,
        bucket: &str,
        key: &str,
        body: Vec<u8>,
        meta: BTreeMap<String, String>,
        if_match: Option<&str>,
        if_none_match_star: bool,
    ) -> Result<Arc<StoredObject>, CondFail> {
        let _guard = self.cond_lock.lock().unwrap();
        let existing = self.get_ref(bucket, key);
        if let Some(want) = if_match {
            match &existing {
                None => return Err(CondFail::NoSuchKey),
                Some(o) => {
                    if !etag_matches(want, &o.etag) {
                        return Err(CondFail::Precondition);
                    }
                }
            }
        }
        if if_none_match_star && existing.is_some() {
            return Err(CondFail::Precondition);
        }
        if !self.strict_buckets {
            self.buckets.lock().unwrap().insert(bucket.to_string());
        }
        let obj = Arc::new(self.memory.put_sync(bucket, key, body, meta));
        self.objects.lock().unwrap().insert(
            (bucket.to_string(), key.to_string()),
            SideObject {
                obj: obj.clone(),
                last_modified_ms: now_ms(),
            },
        );
        self.save();
        Ok(obj)
    }

    fn delete_one_locked(
        &self,
        bucket: &str,
        key: &str,
        if_match: Option<&str>,
    ) -> Result<bool, CondFail> {
        let existing = self.get_ref(bucket, key);
        if let Some(want) = if_match {
            if let Some(o) = &existing {
                if !etag_matches(want, &o.etag) {
                    return Err(CondFail::Precondition);
                }
            }
        }
        let existed = existing.is_some();
        if existed {
            self.memory.delete_sync(bucket, &[key.to_string()]);
            self.objects
                .lock()
                .unwrap()
                .remove(&(bucket.to_string(), key.to_string()));
        }
        Ok(existed)
    }

    /// Delete one key, optionally requiring an ETag match. Returns `Err` on
    /// ETag mismatch; missing keys succeed (idempotent delete). The mutation
    /// and its persistence snapshot happen under the same write lock so a
    /// concurrent PUT cannot be overwritten by a stale snapshot.
    pub fn delete_one(
        &self,
        bucket: &str,
        key: &str,
        if_match: Option<&str>,
    ) -> Result<bool, CondFail> {
        let _guard = self.cond_lock.lock().unwrap();
        let existed = self.delete_one_locked(bucket, key, if_match)?;
        if existed {
            self.save();
        }
        Ok(existed)
    }

    /// Batched deletes under one write lock and one persistence snapshot.
    pub fn delete_batch(
        &self,
        bucket: &str,
        items: &[(String, Option<String>)],
    ) -> Vec<Result<bool, CondFail>> {
        let _guard = self.cond_lock.lock().unwrap();
        let mut out = Vec::with_capacity(items.len());
        let mut any_deleted = false;
        for (key, if_match) in items {
            let res = self.delete_one_locked(bucket, key, if_match.as_deref());
            if matches!(res, Ok(true)) {
                any_deleted = true;
            }
            out.push(res);
        }
        if any_deleted {
            self.save();
        }
        out
    }

    pub fn remove_bucket(&self, bucket: &str) {
        let _guard = self.cond_lock.lock().unwrap();
        self.buckets.lock().unwrap().remove(bucket);
        self.save();
    }

    pub fn get_ref(&self, bucket: &str, key: &str) -> Option<Arc<StoredObject>> {
        self.objects
            .lock()
            .unwrap()
            .get(&(bucket.to_string(), key.to_string()))
            .map(|s| s.obj.clone())
    }

    pub fn get(&self, bucket: &str, key: &str) -> Option<StoredObject> {
        self.get_ref(bucket, key).map(|o| (*o).clone())
    }

    pub fn last_modified_ms(&self, bucket: &str, key: &str) -> Option<u64> {
        self.objects
            .lock()
            .unwrap()
            .get(&(bucket.to_string(), key.to_string()))
            .map(|s| s.last_modified_ms)
    }

    pub fn all_keys(&self, bucket: &str) -> Vec<String> {
        self.objects
            .lock()
            .unwrap()
            .keys()
            .filter(|(b, _)| b == bucket)
            .map(|(_, k)| k.clone())
            .collect()
    }

    /// S3-style LIST without cloning object bodies. Supports prefix,
    /// start-after/continuation token, delimiter grouping into CommonPrefixes,
    /// and max-keys pagination over the combined Content/CommonPrefixes set.
    pub fn list_meta(
        &self,
        bucket: &str,
        prefix: &str,
        start_after: Option<&str>,
        delimiter: &str,
        max_keys: usize,
    ) -> ListPage {
        let objects = self.objects.lock().unwrap();
        let mut contents: Vec<ListMeta> = Vec::new();
        let mut common: BTreeSet<String> = BTreeSet::new();
        for ((b, key), side) in objects.iter() {
            if b != bucket || !key.starts_with(prefix) {
                continue;
            }
            if let Some(t) = start_after {
                if key.as_str() <= t {
                    continue;
                }
            }
            if !delimiter.is_empty() {
                let rest = &key[prefix.len()..];
                if let Some(pos) = rest.find(delimiter) {
                    let cp = format!("{}{}", prefix, &rest[..pos + delimiter.len()]);
                    common.insert(cp);
                    continue;
                }
            }
            contents.push(ListMeta {
                key: key.clone(),
                size: side.obj.body.len() as u64,
                etag: side.obj.etag.clone(),
                last_modified_ms: side.last_modified_ms,
            });
        }
        // Merge Contents and CommonPrefixes in lexicographic order so
        // max-keys counts both, as S3 does.
        enum Item {
            Entry(ListMeta),
            Prefix(String),
        }
        let mut items: Vec<(String, Item)> = Vec::new();
        for e in contents {
            items.push((e.key.clone(), Item::Entry(e)));
        }
        for p in common {
            items.push((p.clone(), Item::Prefix(p)));
        }
        items.sort_by(|a, b| a.0.cmp(&b.0));
        let next = if items.len() > max_keys {
            items.truncate(max_keys);
            items.last().map(|(name, _)| name.clone())
        } else {
            None
        };
        let mut entries = Vec::new();
        let mut common_prefixes = Vec::new();
        for (_, item) in items {
            match item {
                Item::Entry(e) => entries.push(e),
                Item::Prefix(p) => common_prefixes.push(p),
            }
        }
        ListPage {
            entries,
            common_prefixes,
            next,
        }
    }

    pub fn delete(&self, bucket: &str, keys: &[String]) -> Vec<String> {
        let _guard = self.cond_lock.lock().unwrap();
        let deleted = self.memory.delete_sync(bucket, keys);
        {
            let mut objects = self.objects.lock().unwrap();
            for k in keys {
                objects.remove(&(bucket.to_string(), k.clone()));
            }
        }
        self.save();
        deleted
    }

    pub fn crash_lose_last(&self, n: usize) -> usize {
        let _guard = self.cond_lock.lock().unwrap();
        let lost = self.memory.crash_lose_last(n);
        // Build records can restore previous bodies; mirror it cheaply by
        // rebuilding the Arc map only on this admin/crash path.
        let old: BTreeMap<(String, String), u64> = self
            .objects
            .lock()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.last_modified_ms))
            .collect();
        let snap = self.memory.snapshot();
        let now = now_ms();
        let mut objects = self.objects.lock().unwrap();
        objects.clear();
        for (b, k, o) in snap.objects {
            let ts = old.get(&(b.clone(), k.clone())).copied().unwrap_or(now);
            objects.insert(
                (b, k),
                SideObject {
                    obj: Arc::new(o),
                    last_modified_ms: ts,
                },
            );
        }
        drop(objects);
        self.save();
        lost
    }

    pub fn snapshot(&self) -> MemorySnapshot {
        self.memory.snapshot()
    }

    pub fn import_snapshot(&self, snap: &MemorySnapshot) {
        let _guard = self.cond_lock.lock().unwrap();
        self.memory.import_snapshot(snap);
        let now = now_ms();
        let mut side = BTreeMap::new();
        let mut buckets = self.buckets.lock().unwrap();
        buckets.clear();
        for (b, k, o) in &snap.objects {
            buckets.insert(b.clone());
            side.insert(
                (b.clone(), k.clone()),
                SideObject {
                    obj: Arc::new(o.clone()),
                    last_modified_ms: now,
                },
            );
        }
        drop(buckets);
        *self.objects.lock().unwrap() = side;
        self.save();
    }

    pub fn reset(&self) {
        let _guard = self.cond_lock.lock().unwrap();
        self.memory.clear();
        self.faults.clear();
        self.buckets.lock().unwrap().clear();
        self.objects.lock().unwrap().clear();
        self.uploads.lock().unwrap().clear();
        *self.usage_ratio.lock().unwrap() = 0.0;
        *self.write_bytes.lock().unwrap() = vec![0; 20];
        self.stats.reset();
        self.save();
    }

    pub fn usage(&self) -> f64 {
        *self.usage_ratio.lock().unwrap()
    }

    pub fn set_usage(&self, ratio: f64) {
        *self.usage_ratio.lock().unwrap() = ratio;
    }

    pub fn write_bytes(&self) -> Vec<u64> {
        self.write_bytes.lock().unwrap().clone()
    }

    pub fn set_write_bytes(&self, vals: Vec<u64>) {
        *self.write_bytes.lock().unwrap() = vals;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_tracks_guard_and_resets() {
        let st = Stats::default();
        let mut g = st.begin("GET");
        g.bytes = 5;
        g.finish();
        {
            let _g = st.begin("PUT");
        }
        st.finish("PUT", 10, 2.0, true);
        st.finish("PUT", 10, 4.0, false);
        st.finish("HEAD", 0, 1.0, false);
        let snap = st.snapshot();
        assert_eq!(snap.ops["GET"].count, 1);
        assert_eq!(snap.ops["GET"].bytes, 5);
        assert_eq!(snap.ops["GET"].inflight, 0);
        assert_eq!(snap.ops["PUT"].count, 2);
        assert_eq!(snap.ops["PUT"].bytes, 20);
        assert_eq!(snap.ops["PUT"].errors, 1);
        assert!(snap.ops["PUT"].p99_ms >= 4.0);
        assert_eq!(snap.ops["PUT"].p50_ms, 4.0);
        assert_eq!(snap.ops["HEAD"].count, 1);
        // inflight-only op appears in snapshot
        let _live = st.begin("DELETE");
        assert_eq!(st.snapshot().ops["DELETE"].inflight, 1);
        drop(_live);
        st.reset();
        assert!(st.snapshot().ops.is_empty());
    }

    #[test]
    fn mock_store_admin_helpers() {
        let dir = std::env::temp_dir().join(format!("mocks3-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let st = MockStore::new(Some(dir.clone()), Arc::new(FaultEngine::new()));
        st.put("b", "k", b"v".to_vec(), BTreeMap::new());
        st.set_usage(0.9);
        assert_eq!(st.usage(), 0.9);
        assert_eq!(st.write_bytes().len(), 20);
        st.set_write_bytes(vec![1, 2]);
        assert_eq!(st.write_bytes(), vec![1, 2]);
        let snap = st.snapshot();
        assert_eq!(snap.objects.len(), 1);
        st.delete("b", &["k".into()]);
        assert!(st.get("b", "k").is_none());
        st.import_snapshot(&snap);
        assert!(st.get("b", "k").is_some());
        st.reset();
        assert!(st.get("b", "k").is_none());
        assert_eq!(st.usage(), 0.0);
        // Restart loads saved state
        st.put("b", "k2", b"v".to_vec(), BTreeMap::new());
        let st2 = MockStore::new(Some(dir.clone()), Arc::new(FaultEngine::new()));
        assert!(st2.get("b", "k2").is_some());
        // New store without data dir works too.
        let st3 = MockStore::new(None, Arc::new(FaultEngine::new()));
        assert_eq!(st3.snapshot().objects.len(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bucket_manifest_persists_empty_and_strict_buckets_across_restart() {
        let dir = std::env::temp_dir().join(format!("mocks3-store-buckets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let st = MockStore::with_strict(Some(dir.clone()), Arc::new(FaultEngine::new()), true);
        st.create_bucket("empty-bucket");
        st.create_bucket("full-bucket");
        assert!(!st.bucket_exists("unknown"));
        st.put("full-bucket", "k", b"v".to_vec(), BTreeMap::new());
        let st2 = MockStore::with_strict(Some(dir.clone()), Arc::new(FaultEngine::new()), true);
        assert!(st2.bucket_exists("empty-bucket"));
        assert!(st2.bucket_exists("full-bucket"));
        assert!(!st2.bucket_exists("unknown"));
        assert_eq!(
            st2.buckets(),
            vec!["empty-bucket".to_string(), "full-bucket".to_string()]
        );
        assert_eq!(st2.get_ref("full-bucket", "k").unwrap().body, b"v");
        st2.remove_bucket("empty-bucket");
        let st3 = MockStore::with_strict(Some(dir.clone()), Arc::new(FaultEngine::new()), true);
        assert!(!st3.bucket_exists("empty-bucket"));
        assert!(st3.bucket_exists("full-bucket"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn list_meta_carries_last_modified_and_common_prefixes_without_body_clones() {
        let st = MockStore::new(None, Arc::new(FaultEngine::new()));
        st.put("b", "kv/a/1", b"one".to_vec(), BTreeMap::new());
        st.put("b", "kv/a/2", b"two".to_vec(), BTreeMap::new());
        st.put("b", "kv/a/x/3", b"three".to_vec(), BTreeMap::new());
        // get_ref shares the same Arc body handle (no per-GET body copy).
        let a1 = st.get_ref("b", "kv/a/1").unwrap();
        let a2 = st.get_ref("b", "kv/a/1").unwrap();
        assert!(Arc::ptr_eq(&a1, &a2));
        assert!(st.last_modified_ms("b", "kv/a/1").unwrap() > 0);
        let page = st.list_meta("b", "kv/a/", None, "/", 10);
        let keys: Vec<&str> = page.entries.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, vec!["kv/a/1", "kv/a/2"]);
        assert_eq!(page.common_prefixes, vec!["kv/a/x/".to_string()]);
        assert!(page.entries.iter().all(|e| e.last_modified_ms > 0));
        assert!(page.next.is_none());
        // max-keys accounts for both Contents and CommonPrefixes.
        let p1 = st.list_meta("b", "kv/a/", None, "/", 2);
        assert_eq!(p1.entries.len(), 2);
        assert!(p1.common_prefixes.is_empty());
        assert_eq!(p1.next.as_deref(), Some("kv/a/2"));
        let p2 = st.list_meta("b", "kv/a/", p1.next.as_deref(), "/", 2);
        assert!(p2.entries.is_empty());
        assert_eq!(p2.common_prefixes, vec!["kv/a/x/".to_string()]);
        assert!(p2.next.is_none());
    }

    #[test]
    fn concurrent_put_delete_persistence_stays_consistent_with_memory() {
        let dir = std::env::temp_dir().join(format!("mocks3-store-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let st = Arc::new(MockStore::new(
            Some(dir.clone()),
            Arc::new(FaultEngine::new()),
        ));
        let mut handles = Vec::new();
        for t in 0..8u64 {
            let st = st.clone();
            handles.push(std::thread::spawn(move || {
                for i in 0..60u64 {
                    let key = format!("k-{t}-{i}");
                    st.put("b", &key, vec![t as u8], BTreeMap::new());
                    // Delete a previously written key every iteration to force
                    // interleaved DELETE saves with concurrent PUT saves.
                    if i > 0 {
                        let del = format!("k-{t}-{}", i - 1);
                        let _ = st.delete_one("b", &del, None);
                    }
                    if i % 7 == 0 {
                        st.save();
                    }
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let expected = st.snapshot();
        assert!(!expected.objects.is_empty());
        let reloaded = MockStore::new(Some(dir.clone()), Arc::new(FaultEngine::new()));
        assert_eq!(reloaded.snapshot(), expected);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
