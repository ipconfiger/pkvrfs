//! vs3: virtual S3 endpoint for kvcat scale tests.
//!
//! Metadata bucket objects are stored as real files (atomic rename, unlimited
//! streaming bodies). The data bucket `kv/` is virtual: LIST/HEAD/DeleteObjects
//! are answered from a deterministic key index (sorted first 8 hash bytes +
//! index, 12 bytes/object) and a presence bitmap.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE, ETAG, LAST_MODIFIED};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::Router;
use futures::StreamExt;
use md5::{Digest, Md5};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use kvs3_common::key::{key_id, parse_object_key};

use crate::keys::KeyStream;

#[derive(Clone)]
pub struct OpDelays {
    pub get: u64,
    pub put: u64,
    pub list: u64,
    pub delete: u64,
}

pub struct Vs3State {
    pub data_dir: PathBuf,
    pub meta_bucket: String,
    pub data_bucket: String,
    pub ns: String,
    pub keys: KeyStream,
    pub capacity: u64,
    pub index: Vec<[u8; 12]>,
    pub present: RwLock<Vec<u64>>,
    pub delays: OpDelays,
    pub error_rate: f64,
    pub delete_fail_keys: HashSet<String>,
    pub delete_fail_prefix: Option<String>,
    pub write_bytes: AtomicU64,
    pub rng: AtomicU64,
    key_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    tmp_counter: AtomicU64,
}

fn bit_byte_idx(i: u64) -> (usize, u64) {
    ((i / 64) as usize, 1u64 << (i % 64))
}

impl Vs3State {
    pub fn is_present(&self, i: u64) -> bool {
        if i >= self.capacity {
            return false;
        }
        let (w, bit) = bit_byte_idx(i);
        let map = self.present.read().unwrap();
        map.get(w).map(|x| *x & bit != 0).unwrap_or(false)
    }

    pub fn set_present(&self, i: u64) {
        if i >= self.capacity {
            return;
        }
        let (w, bit) = bit_byte_idx(i);
        let mut map = self.present.write().unwrap();
        if let Some(x) = map.get_mut(w) {
            *x |= bit;
        }
    }

    pub fn clear_present(&self, i: u64) {
        if i >= self.capacity {
            return;
        }
        let (w, bit) = bit_byte_idx(i);
        let mut map = self.present.write().unwrap();
        if let Some(x) = map.get_mut(w) {
            *x &= !bit;
        }
    }

    fn index_at(&self, pos: usize) -> u64 {
        let rec = &self.index[pos];
        u32::from_be_bytes([rec[8], rec[9], rec[10], rec[11]]) as u64
    }

    fn key_at_pos(&self, pos: usize) -> String {
        self.keys.object_key(&self.ns, self.index_at(pos))
    }

    pub fn lookup_hash(&self, hash: &[u8; 32]) -> Option<u64> {
        let prefix = &hash[..8];
        let pos = self.index.partition_point(|r| r[..8] < *prefix);
        for rec in self.index.iter().skip(pos) {
            if rec[..8] != *prefix {
                break;
            }
            let idx = u32::from_be_bytes([rec[8], rec[9], rec[10], rec[11]]) as u64;
            if self.keys.hash(idx) == *hash {
                return Some(idx);
            }
        }
        None
    }

    fn lower_bound_key(&self, target: &str) -> usize {
        let mut lo = 0usize;
        let mut hi = self.index.len();
        while lo < hi {
            let mid = (lo + hi) / 2;
            let k = self.key_at_pos(mid);
            if k.as_str() < target {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }

    fn key_lock(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.key_locks.lock().unwrap();
        locks
            .entry(key.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    fn next_u64(&self) -> u64 {
        let mut cur = self.rng.load(Ordering::Relaxed);
        loop {
            let mut x = cur;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            match self
                .rng
                .compare_exchange_weak(cur, x, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return x,
                Err(v) => cur = v,
            }
        }
    }

    fn next_tmp(&self) -> u64 {
        self.tmp_counter.fetch_add(1, Ordering::Relaxed)
    }
}

fn build_index(keys: KeyStream, capacity: u64) -> Result<Vec<[u8; 12]>, String> {
    if capacity > u32::MAX as u64 {
        return Err("capacity exceeds u32 index storage".into());
    }
    let mut index: Vec<[u8; 12]> = Vec::with_capacity(capacity as usize);
    for i in 0..capacity {
        let h = keys.hash(i);
        let mut rec = [0u8; 12];
        rec[..8].copy_from_slice(&h[..8]);
        rec[8..12].copy_from_slice(&(i as u32).to_be_bytes());
        index.push(rec);
    }
    index.sort_unstable_by(|a, b| {
        let o = a[..8].cmp(&b[..8]);
        if o != std::cmp::Ordering::Equal {
            return o;
        }
        let ia = u32::from_be_bytes([a[8], a[9], a[10], a[11]]) as u64;
        let ib = u32::from_be_bytes([b[8], b[9], b[10], b[11]]) as u64;
        keys.hash(ia).cmp(&keys.hash(ib))
    });
    Ok(index)
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                let hi = (b[i + 1] as char).to_digit(16);
                let lo = (b[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (hi, lo) {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                    continue;
                }
                out.push(b[i]);
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_query(q: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        match pair.split_once('=') {
            Some((k, v)) => {
                out.insert(pct_decode(k), pct_decode(v));
            }
            None => {
                out.insert(pct_decode(pair), String::new());
            }
        }
    }
    out
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

fn xml_response(status: StatusCode, xml: String) -> Response {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "application/xml")
        .body(Body::from(xml))
        .unwrap()
}

fn s3_error(status: StatusCode, code: &str, msg: &str) -> Response {
    let xml = format!(
        "<Error><Code>{}</Code><Message>{}</Message></Error>",
        xml_escape(code),
        xml_escape(msg)
    );
    xml_response(status, xml)
}

fn etag_matches(want: &str, current: &str) -> bool {
    let a = want.trim().trim_matches('"');
    let b = current.trim().trim_matches('"');
    a == b
}

fn etag_sidecar(path: &Path) -> PathBuf {
    let mut p = path.as_os_str().to_os_string();
    p.push(".vs3etag");
    PathBuf::from(p)
}

async fn etag_for(path: &Path) -> Option<String> {
    if tokio::fs::metadata(path).await.is_err() {
        return None;
    }
    if let Ok(s) = tokio::fs::read_to_string(etag_sidecar(path)).await {
        let t = s.trim().to_string();
        if !t.is_empty() {
            return Some(t);
        }
    }
    let mut f = tokio::fs::File::open(path).await.ok()?;
    let mut hasher = Md5::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).await.ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(format!("\"{}\"", hex::encode(hasher.finalize())))
}

fn safe_meta_path(st: &Vs3State, key: &str) -> Result<PathBuf, String> {
    if key.is_empty() || key.starts_with('/') {
        return Err("invalid key".into());
    }
    let mut p = st.data_dir.clone();
    p.push(&st.meta_bucket);
    for comp in key.split('/') {
        if comp.is_empty() || comp == "." || comp == ".." || comp.contains('\\') {
            return Err("invalid key component".into());
        }
        p.push(comp);
    }
    Ok(p)
}

async fn drain_body(body: Body) -> u64 {
    let mut total = 0u64;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        if let Ok(b) = chunk {
            total += b.len() as u64;
        }
    }
    total
}

async fn delay_for(_st: &Vs3State, op_delay_ms: u64) {
    if op_delay_ms > 0 {
        tokio::time::sleep(Duration::from_millis(op_delay_ms)).await;
    }
}

async fn handle_meta_put(st: &Vs3State, key: &str, headers: &HeaderMap, body: Body) -> Response {
    let path = match safe_meta_path(st, key) {
        Ok(p) => p,
        Err(e) => return s3_error(StatusCode::BAD_REQUEST, "InvalidKey", &e),
    };
    let lock = st.key_lock(key);
    let _guard = lock.lock().await;
    let current = etag_for(&path).await;
    if let Some(im) = headers.get("if-match").and_then(|v| v.to_str().ok()) {
        match &current {
            None => {
                drain_body(body).await;
                return s3_error(StatusCode::NOT_FOUND, "NoSuchKey", "object does not exist");
            }
            Some(cur) if im == "*" || etag_matches(im, cur) => {}
            Some(_) => {
                drain_body(body).await;
                return s3_error(
                    StatusCode::PRECONDITION_FAILED,
                    "PreconditionFailed",
                    "If-Match mismatch",
                );
            }
        }
    }
    if let Some(inm) = headers.get("if-none-match").and_then(|v| v.to_str().ok()) {
        if inm != "*" {
            drain_body(body).await;
            return s3_error(
                StatusCode::NOT_IMPLEMENTED,
                "NotImplemented",
                "If-None-Match only supports *",
            );
        }
        if current.is_some() {
            drain_body(body).await;
            return s3_error(
                StatusCode::PRECONDITION_FAILED,
                "PreconditionFailed",
                "object already exists",
            );
        }
    }
    if let Some(parent) = path.parent() {
        if let Err(e) = tokio::fs::create_dir_all(parent).await {
            return s3_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "InternalError",
                &e.to_string(),
            );
        }
    }
    let tmp = {
        let mut p = path.as_os_str().to_os_string();
        p.push(format!(".vs3tmp-{}", st.next_tmp()));
        PathBuf::from(p)
    };
    let mut file = match tokio::fs::File::create(&tmp).await {
        Ok(f) => f,
        Err(e) => {
            drain_body(body).await;
            return s3_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "InternalError",
                &e.to_string(),
            );
        }
    };
    let mut hasher = Md5::new();
    let mut total = 0u64;
    let mut stream = body.into_data_stream();
    let mut failed: Option<String> = None;
    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(b) => {
                hasher.update(&b);
                total += b.len() as u64;
                if let Err(e) = file.write_all(&b).await {
                    failed = Some(e.to_string());
                    break;
                }
            }
            Err(e) => {
                failed = Some(e.to_string());
                break;
            }
        }
    }
    if let Some(e) = failed {
        drop(file);
        let _ = tokio::fs::remove_file(&tmp).await;
        return s3_error(StatusCode::BAD_REQUEST, "IncompleteBody", &e);
    }
    if let Err(e) = file.flush().await {
        drop(file);
        let _ = tokio::fs::remove_file(&tmp).await;
        return s3_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalError",
            &e.to_string(),
        );
    }
    drop(file);
    let etag = format!("\"{}\"", hex::encode(hasher.finalize()));
    if let Err(e) = tokio::fs::rename(&tmp, &path).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return s3_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "InternalError",
            &e.to_string(),
        );
    }
    let _ = tokio::fs::write(etag_sidecar(&path), format!("{etag}\n")).await;
    st.write_bytes.fetch_add(total, Ordering::Relaxed);
    Response::builder()
        .status(StatusCode::OK)
        .header(ETAG, etag)
        .header(CONTENT_LENGTH, "0")
        .body(Body::empty())
        .unwrap()
}

fn stream_file_body(path: PathBuf) -> Body {
    let stream = futures::stream::unfold(
        (None::<tokio::fs::File>, path),
        |(file_opt, path)| async move {
            let mut file = match file_opt {
                Some(f) => f,
                None => match tokio::fs::File::open(&path).await {
                    Ok(f) => f,
                    Err(e) => {
                        return Some((
                            Err(std::io::Error::new(e.kind(), e.to_string())),
                            (None, path),
                        ))
                    }
                },
            };
            let mut buf = vec![0u8; 64 * 1024];
            match file.read(&mut buf).await {
                Ok(0) => None,
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok(Bytes::from(buf)), (Some(file), path)))
                }
                Err(e) => Some((
                    Err(std::io::Error::new(e.kind(), e.to_string())),
                    (Some(file), path),
                )),
            }
        },
    );
    Body::from_stream(stream)
}

async fn handle_meta_get(st: &Vs3State, key: &str, method: &str, headers: &HeaderMap) -> Response {
    let path = match safe_meta_path(st, key) {
        Ok(p) => p,
        Err(e) => return s3_error(StatusCode::BAD_REQUEST, "InvalidKey", &e),
    };
    let meta = match tokio::fs::metadata(&path).await {
        Ok(m) if m.is_file() => m,
        _ => return s3_error(StatusCode::NOT_FOUND, "NoSuchKey", "object does not exist"),
    };
    let etag = etag_for(&path).await.unwrap_or_else(|| "\"\"".into());
    let len = meta.len();
    if method == "HEAD" {
        return Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_LENGTH, len.to_string())
            .header(ETAG, etag)
            .header(LAST_MODIFIED, "Mon, 01 Jan 2026 00:00:00 GMT")
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(Body::empty())
            .unwrap();
    }
    let _ = headers;
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_LENGTH, len.to_string())
        .header(ETAG, etag)
        .header(LAST_MODIFIED, "Mon, 01 Jan 2026 00:00:00 GMT")
        .header(CONTENT_TYPE, "application/octet-stream")
        .body(stream_file_body(path))
        .unwrap()
}

fn collect_real_files(root: &Path, dir: &Path, out: &mut Vec<(String, u64)>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if name.contains(".vs3etag") || name.contains(".vs3tmp-") {
            continue;
        }
        match ent.file_type() {
            Ok(ft) if ft.is_dir() => collect_real_files(root, &p, out),
            Ok(ft) if ft.is_file() => {
                if let Ok(rel) = p.strip_prefix(root) {
                    let key = rel
                        .components()
                        .map(|c| c.as_os_str().to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join("/");
                    let len = ent.metadata().map(|m| m.len()).unwrap_or(0);
                    out.push((key, len));
                }
            }
            _ => {}
        }
    }
}

fn real_file_etag(st: &Vs3State, key: &str) -> String {
    if let Ok(p) = safe_meta_path(st, key) {
        if let Ok(s) = std::fs::read_to_string(etag_sidecar(&p)) {
            let t = s.trim().to_string();
            if !t.is_empty() {
                return t;
            }
        }
        if let Ok(bytes) = std::fs::read(&p) {
            let mut h = Md5::new();
            h.update(&bytes);
            return format!("\"{}\"", hex::encode(h.finalize()));
        }
    }
    "\"\"".into()
}

fn list_xml(bucket: &str, entries: &[(String, u64, String)], next: Option<&str>) -> String {
    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListBucketResult>");
    out.push_str(&format!("<Name>{}</Name>", xml_escape(bucket)));
    out.push_str(&format!("<KeyCount>{}</KeyCount>", entries.len()));
    out.push_str(&format!(
        "<IsTruncated>{}</IsTruncated>",
        if next.is_some() { "true" } else { "false" }
    ));
    for (key, size, etag) in entries {
        out.push_str("<Contents>");
        out.push_str(&format!("<Key>{}</Key>", xml_escape(key)));
        out.push_str(&format!("<Size>{size}</Size>"));
        out.push_str(&format!("<ETag>{}</ETag>", xml_escape(etag)));
        out.push_str("<LastModified>2026-01-01T00:00:00.000Z</LastModified>");
        out.push_str("</Contents>");
    }
    if let Some(t) = next {
        out.push_str(&format!(
            "<NextContinuationToken>{}</NextContinuationToken>",
            xml_escape(t)
        ));
    }
    out.push_str("</ListBucketResult>");
    out
}

fn handle_real_list(st: &Vs3State, query: &str) -> Response {
    let params = parse_query(query);
    let prefix = params.get("prefix").cloned().unwrap_or_default();
    let max = params
        .get("max-keys")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(1000)
        .min(1000);
    let token = params.get("continuation-token").cloned();
    let root = st.data_dir.join(&st.meta_bucket);
    let mut files = Vec::new();
    collect_real_files(&root, &root, &mut files);
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut entries = Vec::new();
    let mut next = None;
    for (k, len) in files {
        if !k.starts_with(&prefix) {
            continue;
        }
        if let Some(t) = token.as_deref() {
            if k.as_str() <= t {
                continue;
            }
        }
        if entries.len() >= max {
            next = entries
                .last()
                .map(|(k, _, _): &(String, u64, String)| k.clone());
            break;
        }
        let etag = real_file_etag(st, &k);
        entries.push((k, len, etag));
    }
    let xml = list_xml(&st.meta_bucket, &entries, next.as_deref());
    xml_response(StatusCode::OK, xml)
}

fn handle_virtual_list(st: &Vs3State, query: &str) -> Response {
    let params = parse_query(query);
    let prefix = params.get("prefix").cloned().unwrap_or_default();
    let max = params
        .get("max-keys")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(1000)
        .min(1000);
    let token = params.get("continuation-token").cloned();
    let mut start = st.lower_bound_key(&prefix);
    if let Some(t) = token.as_deref() {
        let mut s = st.lower_bound_key(t);
        while s < st.index.len() && st.key_at_pos(s).as_str() <= t {
            s += 1;
        }
        if s > start {
            start = s;
        }
    }
    let all_prefix = format!("kv/{}/", st.ns);
    let broad = prefix.is_empty() || all_prefix.starts_with(&prefix);
    let mut entries: Vec<(String, u64, String)> = Vec::new();
    let mut next: Option<String> = None;
    let mut pos = start;
    while pos < st.index.len() {
        let idx = st.index_at(pos);
        let key = if broad && !st.is_present(idx) {
            String::new()
        } else {
            st.key_at_pos(pos)
        };
        if !key.is_empty() {
            if !prefix.is_empty() && !key.starts_with(&prefix) {
                if key.as_str() > prefix.as_str() {
                    break;
                }
                pos += 1;
                continue;
            }
            if st.is_present(idx) {
                let etag = format!("\"{}\"", st.keys.xxh3_hex(idx));
                entries.push((key, st.keys.object_len(idx) as u64, etag));
                if entries.len() >= max {
                    let mut p2 = pos + 1;
                    while p2 < st.index.len() {
                        let idx2 = st.index_at(p2);
                        if broad && !st.is_present(idx2) {
                            p2 += 1;
                            continue;
                        }
                        let key2 = st.key_at_pos(p2);
                        if !prefix.is_empty() && !key2.starts_with(&prefix) {
                            break;
                        }
                        if st.is_present(idx2) {
                            next = entries.last().map(|e| e.0.clone());
                            let _ = key2;
                            break;
                        }
                        p2 += 1;
                    }
                    break;
                }
            }
        }
        pos += 1;
    }
    if max == 0 {
        entries.clear();
    }
    let xml = list_xml(&st.data_bucket, &entries, next.as_deref());
    xml_response(StatusCode::OK, xml)
}

async fn handle_virtual_put(st: &Vs3State, key: &str, body: Body) -> Response {
    let drained = drain_body(body).await;
    st.write_bytes.fetch_add(drained, Ordering::Relaxed);
    let parsed = parse_object_key(key);
    let mut etag_val = "\"0\"".to_string();
    if let Ok((ns, hash, group)) = parsed {
        if ns == st.ns && group == 0 && hash.len() == 32 {
            let arr: [u8; 32] = hash.clone().try_into().unwrap_or([0u8; 32]);
            if let Some(idx) = st.lookup_hash(&arr) {
                st.set_present(idx);
                etag_val = format!("\"{}\"", st.keys.xxh3_hex(idx));
            }
        }
    }
    Response::builder()
        .status(StatusCode::OK)
        .header(ETAG, etag_val)
        .header(CONTENT_LENGTH, "0")
        .body(Body::empty())
        .unwrap()
}

fn handle_virtual_get_or_head(st: &Vs3State, key: &str, method: &str) -> Response {
    let (ns, hash, group) = match parse_object_key(key) {
        Ok(v) => v,
        Err(_) => return s3_error(StatusCode::NOT_FOUND, "NoSuchKey", "object does not exist"),
    };
    if ns != st.ns || group != 0 || hash.len() != 32 {
        return s3_error(StatusCode::NOT_FOUND, "NoSuchKey", "object does not exist");
    }
    let arr: [u8; 32] = hash.try_into().unwrap_or([0u8; 32]);
    let Some(idx) = st.lookup_hash(&arr) else {
        return s3_error(StatusCode::NOT_FOUND, "NoSuchKey", "object does not exist");
    };
    if !st.is_present(idx) {
        return s3_error(StatusCode::NOT_FOUND, "NoSuchKey", "object does not exist");
    }
    let len = st.keys.object_len(idx);
    let xxh3 = st.keys.xxh3_hex(idx);
    let etag = format!("\"{}\"", xxh3);
    let parent = st
        .keys
        .parent_key_id(idx)
        .unwrap_or_else(|| "-".to_string());
    if method == "HEAD" {
        return Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_LENGTH, len.to_string())
            .header(ETAG, etag)
            .header(LAST_MODIFIED, "Mon, 01 Jan 2026 00:00:00 GMT")
            .header("x-amz-meta-kv-ns", st.ns.clone())
            .header("x-amz-meta-kv-key", key_id(&arr, 0).unwrap_or_default())
            .header("x-amz-meta-kv-xxh3", xxh3)
            .header("x-amz-meta-kv-len", len.to_string())
            .header("x-amz-meta-kv-pos", st.keys.pos(idx).to_string())
            .header("x-amz-meta-kv-parent", parent)
            .header("x-amz-meta-kv-class", "auto")
            .body(Body::empty())
            .unwrap();
    }
    static ZERO: [u8; 64 * 1024] = [0u8; 64 * 1024];
    let n = len as u64;
    let stream = futures::stream::unfold(n, |rem| async move {
        if rem == 0 {
            None
        } else {
            let take = rem.min(ZERO.len() as u64) as usize;
            Some((
                Ok::<Bytes, std::io::Error>(Bytes::from_static(&ZERO[..take])),
                rem - take as u64,
            ))
        }
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_LENGTH, len.to_string())
        .header(ETAG, etag)
        .header(CONTENT_TYPE, "application/octet-stream")
        .header("x-amz-meta-kv-xxh3", xxh3)
        .body(Body::from_stream(stream))
        .unwrap()
}

fn parse_delete_keys(body: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(body);
    let mut keys = Vec::new();
    let mut rest = text.as_ref();
    while let Some(start) = rest.find("<Key>") {
        let after = &rest[start + 5..];
        let Some(end) = after.find("</Key>") else {
            break;
        };
        keys.push(xml_unescape(&after[..end]));
        rest = &after[end + 6..];
    }
    keys
}

async fn delete_one(st: &Vs3State, bucket: &str, key: &str) {
    if bucket == st.data_bucket {
        if let Ok((ns, hash, group)) = parse_object_key(key) {
            if ns == st.ns && group == 0 && hash.len() == 32 {
                let arr: [u8; 32] = hash.try_into().unwrap_or([0u8; 32]);
                if let Some(idx) = st.lookup_hash(&arr) {
                    st.clear_present(idx);
                }
            }
        }
    } else if let Ok(path) = safe_meta_path(st, key) {
        let _ = tokio::fs::remove_file(&path).await;
        let _ = tokio::fs::remove_file(etag_sidecar(&path)).await;
    }
}

async fn handle_delete_objects(st: &Vs3State, bucket: &str, body: Body) -> Response {
    let bytes = match axum::body::to_bytes(body, 64 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => return s3_error(StatusCode::BAD_REQUEST, "MalformedXML", &e.to_string()),
    };
    let keys = parse_delete_keys(&bytes);
    let mut xml = String::from("<DeleteResult>");
    for key in keys {
        let should_fail = st.delete_fail_keys.contains(&key)
            || st
                .delete_fail_prefix
                .as_deref()
                .map(|p| key.starts_with(p))
                .unwrap_or(false);
        if should_fail {
            xml.push_str(&format!(
                "<Error><Key>{}</Key><Code>AccessDenied</Code></Error>",
                xml_escape(&key)
            ));
        } else {
            delete_one(st, bucket, &key).await;
            xml.push_str(&format!(
                "<Deleted><Key>{}</Key></Deleted>",
                xml_escape(&key)
            ));
        }
    }
    xml.push_str("</DeleteResult>");
    xml_response(StatusCode::OK, xml)
}

async fn handle(State(st): State<Arc<Vs3State>>, req: Request) -> Response {
    let method = req.method().as_str().to_string();
    let uri = req.uri().clone();
    let headers = req.headers().clone();
    let raw_path = uri.path().trim_start_matches('/');
    let path = pct_decode(raw_path);
    let query = uri.query().unwrap_or("").to_string();
    let body = req.into_body();

    if path == "_mock/usage" || path == "/_mock/usage" {
        return Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(r#"{"ratio":0.0}"#))
            .unwrap();
    }
    if path == "_mock/write_bytes" || path == "/_mock/write_bytes" {
        let bytes = st.write_bytes.load(Ordering::Relaxed);
        let units = bytes / (512 * 1000);
        return Response::builder()
            .status(StatusCode::OK)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(format!("{{\"data_units_written\":[{units}]}}")))
            .unwrap();
    }

    // Fault injection for S3 operations.
    let is_delete = query.contains("delete=") || method == "DELETE";
    let op_delay = if is_delete {
        st.delays.delete
    } else if method == "GET" && query.contains("list-type") {
        st.delays.list
    } else if method == "PUT" || method == "POST" {
        st.delays.put
    } else {
        st.delays.get
    };
    delay_for(&st, op_delay).await;
    if st.error_rate > 0.0 {
        let r = st.next_u64() % 1_000_000;
        if (r as f64) / 1_000_000.0 < st.error_rate {
            return s3_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "SlowDown",
                "injected error",
            );
        }
    }

    let (bucket, key) = match path.split_once('/') {
        Some((b, k)) => (b.to_string(), k.to_string()),
        None => (path.clone(), String::new()),
    };
    if bucket.is_empty() {
        return s3_error(
            StatusCode::BAD_REQUEST,
            "InvalidBucketName",
            "missing bucket",
        );
    }
    let is_virtual_bucket = bucket == st.data_bucket;

    if key.is_empty() {
        if method == "POST" && query.contains("delete=") {
            return handle_delete_objects(&st, &bucket, body).await;
        }
        if method == "GET" || method == "HEAD" {
            if is_virtual_bucket {
                return handle_virtual_list(&st, &query);
            }
            return handle_real_list(&st, &query);
        }
        return s3_error(StatusCode::METHOD_NOT_ALLOWED, "MethodNotAllowed", "method");
    }

    if is_virtual_bucket {
        match method.as_str() {
            "PUT" | "POST" => handle_virtual_put(&st, &key, body).await,
            "GET" | "HEAD" => handle_virtual_get_or_head(&st, &key, &method),
            "DELETE" => {
                delete_one(&st, &bucket, &key).await;
                Response::builder()
                    .status(StatusCode::NO_CONTENT)
                    .body(Body::empty())
                    .unwrap()
            }
            _ => s3_error(StatusCode::METHOD_NOT_ALLOWED, "MethodNotAllowed", "method"),
        }
    } else {
        match method.as_str() {
            "PUT" | "POST" => handle_meta_put(&st, &key, &headers, body).await,
            "GET" | "HEAD" => handle_meta_get(&st, &key, &method, &headers).await,
            "DELETE" => {
                if let Ok(p) = safe_meta_path(&st, &key) {
                    let _ = tokio::fs::remove_file(&p).await;
                    let _ = tokio::fs::remove_file(etag_sidecar(&p)).await;
                }
                Response::builder()
                    .status(StatusCode::NO_CONTENT)
                    .body(Body::empty())
                    .unwrap()
            }
            _ => s3_error(StatusCode::METHOD_NOT_ALLOWED, "MethodNotAllowed", "method"),
        }
    }
}

pub struct Vs3Opts {
    pub listen: String,
    pub data_dir: PathBuf,
    pub meta_bucket: String,
    pub data_bucket: String,
    pub ns: String,
    pub seed: String,
    pub capacity: u64,
    pub present_ranges: Vec<(u64, u64)>,
    pub delays: OpDelays,
    pub error_rate: f64,
    pub delete_fail_keys: Vec<String>,
    pub delete_fail_prefix: Option<String>,
}

impl Default for Vs3Opts {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:9100".into(),
            data_dir: PathBuf::from("/tmp/opencode/kvs3-vs3"),
            meta_bucket: "meta".into(),
            data_bucket: "kv".into(),
            ns: "ns".into(),
            seed: "0".into(),
            capacity: 0,
            present_ranges: Vec::new(),
            delays: OpDelays {
                get: 0,
                put: 0,
                list: 0,
                delete: 0,
            },
            error_rate: 0.0,
            delete_fail_keys: Vec::new(),
            delete_fail_prefix: None,
        }
    }
}

fn parse_range(s: &str) -> Result<(u64, u64), String> {
    if let Some((a, b)) = s.split_once("..=") {
        let start: u64 = a.parse().map_err(|_| format!("bad range {s}"))?;
        let end: u64 = b.parse().map_err(|_| format!("bad range {s}"))?;
        Ok((start, end.saturating_add(1)))
    } else if let Some((a, b)) = s.split_once("..") {
        let start: u64 = a.parse().map_err(|_| format!("bad range {s}"))?;
        let end: u64 = b.parse().map_err(|_| format!("bad range {s}"))?;
        Ok((start, end))
    } else {
        let n: u64 = s.parse().map_err(|_| format!("bad range {s}"))?;
        Ok((n, n.saturating_add(1)))
    }
}

pub async fn run(opts: Vs3Opts) -> Result<(), String> {
    if std::fs::create_dir_all(&opts.data_dir).is_err() {
        return Err(format!("cannot create {}", opts.data_dir.display()));
    }
    let keys = KeyStream::new(&opts.seed);
    let k2 = keys.clone();
    let cap = opts.capacity;
    let t0 = std::time::Instant::now();
    let index = tokio::task::spawn_blocking(move || build_index(k2, cap))
        .await
        .map_err(|e| e.to_string())??;
    let bitmap_words = (opts.capacity as usize).div_ceil(64);
    let mut bitmap = vec![0u64; bitmap_words];
    for (start, end) in &opts.present_ranges {
        let hi = (*end).min(opts.capacity);
        for i in *start..hi {
            let (w, bit) = bit_byte_idx(i);
            if let Some(x) = bitmap.get_mut(w) {
                *x |= bit;
            }
        }
    }
    let present_count: u64 = opts
        .present_ranges
        .iter()
        .map(|(a, b)| (*b).min(opts.capacity).saturating_sub(*a))
        .sum();
    let st = Arc::new(Vs3State {
        data_dir: opts.data_dir.clone(),
        meta_bucket: opts.meta_bucket.clone(),
        data_bucket: opts.data_bucket.clone(),
        ns: opts.ns.clone(),
        keys,
        capacity: opts.capacity,
        index,
        present: RwLock::new(bitmap),
        delays: opts.delays.clone(),
        error_rate: opts.error_rate,
        delete_fail_keys: opts.delete_fail_keys.into_iter().collect(),
        delete_fail_prefix: opts.delete_fail_prefix.clone(),
        write_bytes: AtomicU64::new(0),
        rng: AtomicU64::new(0x9E37_79B9_7F4A_7C15),
        key_locks: Mutex::new(HashMap::new()),
        tmp_counter: AtomicU64::new(1),
    });
    let app = Router::new().fallback(handle).with_state(st.clone());
    let listener = tokio::net::TcpListener::bind(&opts.listen)
        .await
        .map_err(|e| format!("bind {}: {e}", opts.listen))?;
    eprintln!(
        "vs3 listening on {} data_dir={} capacity={} present={} index_ms={}",
        opts.listen,
        opts.data_dir.display(),
        opts.capacity,
        present_count,
        t0.elapsed().as_millis()
    );
    axum::serve(listener, app).await.map_err(|e| e.to_string())
}

pub fn parse_cli(args: &[String]) -> Result<Vs3Opts, String> {
    let mut o = Vs3Opts::default();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let next = |i: &mut usize| -> Result<String, String> {
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or_else(|| format!("missing value for {arg}"))
        };
        match arg {
            "--listen" => o.listen = next(&mut i)?,
            "--data-dir" => o.data_dir = PathBuf::from(next(&mut i)?),
            "--meta-bucket" => o.meta_bucket = next(&mut i)?,
            "--data-bucket" | "--bucket" => o.data_bucket = next(&mut i)?,
            "--ns" => o.ns = next(&mut i)?,
            "--seed" => o.seed = next(&mut i)?,
            "--capacity" => {
                o.capacity = next(&mut i)?
                    .parse()
                    .map_err(|_| "bad --capacity".to_string())?
            }
            "--present" => {
                let v = next(&mut i)?;
                for part in v.split(',') {
                    if part.trim().is_empty() {
                        continue;
                    }
                    o.present_ranges.push(parse_range(part.trim())?);
                }
            }
            "--delay-ms" => {
                let d: u64 = next(&mut i)?
                    .parse()
                    .map_err(|_| "bad --delay-ms".to_string())?;
                o.delays = OpDelays {
                    get: d,
                    put: d,
                    list: d,
                    delete: d,
                };
            }
            "--get-delay-ms" => {
                o.delays.get = next(&mut i)?
                    .parse()
                    .map_err(|_| "bad --get-delay-ms".to_string())?
            }
            "--put-delay-ms" => {
                o.delays.put = next(&mut i)?
                    .parse()
                    .map_err(|_| "bad --put-delay-ms".to_string())?
            }
            "--list-delay-ms" => {
                o.delays.list = next(&mut i)?
                    .parse()
                    .map_err(|_| "bad --list-delay-ms".to_string())?
            }
            "--delete-delay-ms" => {
                o.delays.delete = next(&mut i)?
                    .parse()
                    .map_err(|_| "bad --delete-delay-ms".to_string())?
            }
            "--error-rate" => {
                o.error_rate = next(&mut i)?
                    .parse()
                    .map_err(|_| "bad --error-rate".to_string())?
            }
            "--delete-fail" => o.delete_fail_keys.push(next(&mut i)?),
            "--delete-fail-prefix" => o.delete_fail_prefix = Some(next(&mut i)?),
            other => return Err(format!("unknown argument {other}")),
        }
        i += 1;
    }
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_and_xml_helpers() {
        let q = parse_query("list-type=2&prefix=kv%2Fns%2F&continuation-token=a%2Bb");
        assert_eq!(q.get("list-type").map(String::as_str), Some("2"));
        assert_eq!(q.get("prefix").map(String::as_str), Some("kv/ns/"));
        assert_eq!(q.get("continuation-token").map(String::as_str), Some("a+b"));
        assert_eq!(xml_unescape("a&lt;b&amp;c"), "a<b&c");
        assert_eq!(parse_delete_keys(b"<Delete><Object><Key>a</Key></Object><Object><Key>b&amp;c</Key></Object></Delete>"), vec!["a", "b&c"]);
    }

    #[test]
    fn index_lookup_and_lower_bound() {
        let ks = KeyStream::new("0");
        let idx = build_index(ks.clone(), 500).unwrap();
        let st = Vs3State {
            data_dir: PathBuf::from("/tmp/opencode/x"),
            meta_bucket: "meta".into(),
            data_bucket: "kv".into(),
            ns: "ns".into(),
            keys: ks.clone(),
            capacity: 500,
            index: idx,
            present: RwLock::new(vec![0; 8]),
            delays: OpDelays {
                get: 0,
                put: 0,
                list: 0,
                delete: 0,
            },
            error_rate: 0.0,
            delete_fail_keys: HashSet::new(),
            delete_fail_prefix: None,
            write_bytes: AtomicU64::new(0),
            rng: AtomicU64::new(1),
            key_locks: Mutex::new(HashMap::new()),
            tmp_counter: AtomicU64::new(1),
        };
        let h = ks.hash(123);
        assert_eq!(st.lookup_hash(&h), Some(123));
        assert_eq!(st.lookup_hash(&[0u8; 32]), None);
        let mut keys: Vec<String> = (0..500).map(|i| ks.object_key("ns", i)).collect();
        keys.sort();
        for (pos, k) in keys.iter().enumerate() {
            assert_eq!(st.key_at_pos(pos), *k);
            assert_eq!(st.lower_bound_key(k), pos);
        }
    }
}
