use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use kvs3_common::s3::memory::MemorySnapshot;
use kvs3_common::s3::sigv4::{self, verify_request, Credentials};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::faults::{FaultAction, FaultsDoc};
use crate::rustfs_rules::{
    delete_result_xml, error_code_for_status, error_message, error_xml, list_xml,
    strip_meta_prefix, validate_object_name,
};
use crate::store::MockStore;

pub struct AppState {
    pub store: Arc<MockStore>,
    pub no_sigv4: bool,
    pub creds: Credentials,
    pub region: String,
}

pub type Shared = Arc<AppState>;

impl AppState {
    pub fn new(store: Arc<MockStore>, no_sigv4: bool, creds: Credentials, region: String) -> Self {
        Self {
            store,
            no_sigv4,
            creds,
            region,
        }
    }
}

pub fn router(state: Shared) -> Router {
    Router::new()
        .route("/_mock/healthz", get(healthz))
        .route("/_mock/reset", post(reset))
        .route(
            "/_mock/faults",
            get(get_faults).post(set_faults).delete(clear_faults),
        )
        .route("/_mock/crash", post(crash))
        .route("/_mock/usage", get(get_usage).put(set_usage))
        .route(
            "/_mock/write_bytes",
            get(get_write_bytes).put(set_write_bytes),
        )
        .route("/_mock/objects", get(list_objects))
        .route("/_mock/objects/{*key}", get(get_admin_object))
        .route("/_mock/stats", get(stats))
        .route("/_mock/snapshot", get(get_snapshot).put(put_snapshot))
        .route("/{bucket}", get(list_bucket).post(delete_bucket_objects))
        .route(
            "/{bucket}/{*key}",
            get(get_object).head(head_object).put(put_object),
        )
        .with_state(state)
}

// ---------- helpers ----------

fn xml_response(status: u16, body: String) -> Response {
    let mut resp = Response::builder()
        .status(status)
        .body(Body::from(body))
        .unwrap();
    resp.headers_mut()
        .insert("content-type", "application/xml".parse().unwrap());
    resp
}

fn s3_error(status: u16, code: &str, key: Option<&str>) -> Response {
    let msg = error_message(code, key.unwrap_or(""));
    xml_response(status, error_xml(code, &msg, key))
}

fn headers_map(headers: &HeaderMap) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (name, value) in headers.iter() {
        let key = name.as_str().to_ascii_lowercase();
        let val = value.to_str().unwrap_or("").to_string();
        out.insert(key, val);
    }
    out
}

fn extract_bucket(path: &str) -> Option<&str> {
    let rest = path.strip_prefix('/')?;
    if rest.is_empty() {
        return None;
    }
    match rest.split_once('/') {
        Some((b, _)) => {
            if b.is_empty() {
                None
            } else {
                Some(b)
            }
        }
        None => Some(rest),
    }
}

fn extract_bucket_key(path: &str) -> Option<(String, String)> {
    let rest = path.strip_prefix('/')?;
    let (bucket, key) = rest.split_once('/')?;
    if bucket.is_empty() {
        return None;
    }
    Some((bucket.to_string(), key.to_string()))
}

fn authorize(
    state: &Shared,
    method: &str,
    uri: &Uri,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(), Response> {
    if state.no_sigv4 {
        return Ok(());
    }
    let hmap = headers_map(headers);
    let raw_path = sigv4::percent_decode(uri.path());
    let query = uri.query().unwrap_or("");
    match verify_request(
        method,
        &raw_path,
        query,
        &hmap,
        body,
        &state.creds,
        &state.region,
        sigv4::epoch_now(),
        900,
    ) {
        Ok(_) => Ok(()),
        Err(_) => Err(s3_error(403, "AccessDenied", None)),
    }
}

async fn apply_action_delay(state: &Shared, action: &Option<FaultAction>) {
    if let Some(a) = action {
        let jitter = if a.jitter_ms > 0 {
            state.store.faults.jitter(a.jitter_ms)
        } else {
            0
        };
        let delay = a.delay_ms + jitter;
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        if a.hang_ms > 0 {
            tokio::time::sleep(Duration::from_millis(a.hang_ms)).await;
        }
    }
}

fn action_status_response(action: &Option<FaultAction>, key: Option<&str>) -> Option<Response> {
    let a = action.as_ref()?;
    let status = a.status?;
    if status == 200 {
        return None;
    }
    let code = a
        .code
        .clone()
        .unwrap_or_else(|| error_code_for_status(status).to_string());
    Some(s3_error(status, &code, key))
}

fn query_param(query: &str, name: &str) -> Option<String> {
    for part in query.split('&') {
        let (k, v) = match part.split_once('=') {
            Some((k, v)) => (k, v),
            None => (part, ""),
        };
        if sigv4::percent_decode(k) == name {
            return Some(sigv4::percent_decode(v));
        }
    }
    None
}

/// Parse a single `Range: bytes=A-B` header against `total`. Returns
/// `Err(())"` for malformed or unsatisfiable ranges (caller sends 416).
fn parse_range_header(value: &str, total: usize) -> Result<(usize, usize), ()> {
    let s = value.trim();
    let lower = s.to_ascii_lowercase();
    let rest = match lower.strip_prefix("bytes=") {
        Some(_) => &s[6..],
        None => return Err(()),
    };
    if rest.contains(',') || total == 0 {
        return Err(());
    }
    let (a, b) = rest.split_once('-').ok_or(())?;
    let a = a.trim();
    let b = b.trim();
    let (start, end) = if a.is_empty() {
        let n: usize = b.parse().map_err(|_| ())?;
        if n == 0 {
            return Err(());
        }
        (total.saturating_sub(n), total - 1)
    } else {
        let start: usize = a.parse().map_err(|_| ())?;
        if start >= total {
            return Err(());
        }
        let end = if b.is_empty() {
            total - 1
        } else {
            b.parse::<usize>().map_err(|_| ())?
        };
        if end < start {
            return Err(());
        }
        (start, end.min(total - 1))
    };
    if start > end {
        Err(())
    } else {
        Ok((start, end))
    }
}

fn object_response_headers(meta: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut h = BTreeMap::new();
    h.insert("content-type".into(), "application/octet-stream".into());
    for (k, v) in meta {
        h.insert(format!("x-amz-meta-{k}"), v.clone());
    }
    h
}

type HandlerResult = (Response, u64);

// ---------- S3 data plane ----------

async fn get_object(State(st): State<Shared>, uri: Uri, headers: HeaderMap) -> Response {
    let g = st.store.stats.begin("GET");
    let (resp, bytes) = get_object_inner(st.clone(), uri, headers).await;
    let err = resp.status().is_client_error() || resp.status().is_server_error();
    let mut g = g;
    g.bytes = bytes;
    g.error = err;
    g.finish();
    resp
}

async fn get_object_inner(st: Shared, uri: Uri, headers: HeaderMap) -> HandlerResult {
    if let Err(r) = authorize(&st, "GET", &uri, &headers, &[]) {
        return (r, 0);
    }
    let Some((bucket, key)) = extract_bucket_key(uri.path()) else {
        return (s3_error(400, "InvalidRequest", None), 0);
    };
    if let Err((status, code)) = validate_object_name(&key) {
        return (s3_error(status, &code, Some(&key)), 0);
    }
    if st.store.faults.is_unreadable(&key) {
        return (s3_error(503, "SlowDown", Some(&key)), 0);
    }
    let action = st.store.faults.match_rule("GET", &key);
    apply_action_delay(&st, &action).await;
    if let Some(r) = action_status_response(&action, Some(&key)) {
        return (r, 0);
    }
    let Some(obj) = st.store.get(&bucket, &key) else {
        return (s3_error(404, "NoSuchKey", Some(&key)), 0);
    };
    let mut meta = obj.meta.clone();
    if let Some(a) = &action {
        if let Some(over) = &a.meta_override {
            for (k, v) in over {
                let name = k
                    .strip_prefix("x-amz-meta-")
                    .unwrap_or(k)
                    .to_ascii_lowercase();
                meta.insert(name, v.clone());
            }
        }
    }
    let full_len = obj.body.len();
    let mut status = 200u16;
    let mut base_len = full_len;
    let mut content_range: Option<String> = None;
    let mut body = obj.body.clone();
    if let Some(rh) = headers.get("range").and_then(|v| v.to_str().ok()) {
        match parse_range_header(rh, full_len) {
            Ok((rs, re)) => {
                status = 206;
                base_len = re - rs + 1;
                content_range = Some(format!("bytes {rs}-{re}/{full_len}"));
                body = obj.body[rs..=re].to_vec();
            }
            Err(()) => {
                let mut resp = s3_error(416, "InvalidRange", Some(&key));
                resp.headers_mut().insert(
                    "content-range",
                    format!("bytes */{full_len}").parse().unwrap(),
                );
                return (resp, 0);
            }
        }
    }
    let mut chunked = false;
    let mut force_len: Option<usize> = None;
    if let Some(a) = &action {
        if a.zero_body {
            body.clear();
            force_len = Some(0);
        }
        if let Some(n) = a.truncate_bytes {
            body.truncate(n);
        }
        if let Some(n) = a.drop_after_bytes {
            body.truncate(n);
        }
        if let Some(idx) = a.corrupt_at {
            if idx < body.len() {
                body[idx] ^= 0xFF;
            }
        }
        chunked = a.chunked;
    }
    let mut hdrs = object_response_headers(&meta);
    hdrs.insert("etag".into(), format!("\"{}\"", obj.etag));
    if let Some(cr) = &content_range {
        hdrs.insert("content-range".into(), cr.clone());
    }
    if chunked {
        hdrs.insert("transfer-encoding".into(), "chunked".into());
    } else {
        hdrs.insert(
            "content-length".into(),
            force_len.unwrap_or(base_len).to_string(),
        );
    }
    if body.len() < base_len && !chunked {
        hdrs.insert("connection".into(), "close".into());
    }
    let mut builder = Response::builder().status(status);
    for (k, v) in &hdrs {
        builder = builder.header(k, v);
    }
    let resp = builder.body(Body::from(body)).unwrap();
    (resp, base_len as u64)
}

async fn head_object(State(st): State<Shared>, uri: Uri, headers: HeaderMap) -> Response {
    let g = st.store.stats.begin("HEAD");
    let (resp, _) = head_object_inner(st.clone(), uri, headers).await;
    let err = resp.status().is_client_error() || resp.status().is_server_error();
    let mut g = g;
    g.error = err;
    g.finish();
    resp
}

async fn head_object_inner(st: Shared, uri: Uri, headers: HeaderMap) -> HandlerResult {
    if let Err(r) = authorize(&st, "HEAD", &uri, &headers, &[]) {
        return (r, 0);
    }
    let Some((bucket, key)) = extract_bucket_key(uri.path()) else {
        return (s3_error(400, "InvalidRequest", None), 0);
    };
    if let Err((status, code)) = validate_object_name(&key) {
        return (s3_error(status, &code, Some(&key)), 0);
    }
    if st.store.faults.is_unreadable(&key) {
        return (s3_error(503, "SlowDown", Some(&key)), 0);
    }
    let action = st.store.faults.match_rule("HEAD", &key);
    apply_action_delay(&st, &action).await;
    if let Some(r) = action_status_response(&action, Some(&key)) {
        return (r, 0);
    }
    let Some(obj) = st.store.get(&bucket, &key) else {
        return (s3_error(404, "NoSuchKey", Some(&key)), 0);
    };
    let mut meta = obj.meta.clone();
    if let Some(a) = &action {
        if let Some(over) = &a.meta_override {
            for (k, v) in over {
                let name = k
                    .strip_prefix("x-amz-meta-")
                    .unwrap_or(k)
                    .to_ascii_lowercase();
                meta.insert(name, v.clone());
            }
        }
    }
    let hdrs = object_response_headers(&meta);
    let mut builder = Response::builder().status(200);
    builder = builder.header("content-length", obj.body.len().to_string());
    builder = builder.header("etag", format!("\"{}\"", obj.etag));
    for (k, v) in &hdrs {
        builder = builder.header(k, v);
    }
    (builder.body(Body::empty()).unwrap(), 0)
}

async fn put_object(
    State(st): State<Shared>,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let g = st.store.stats.begin("PUT");
    let (resp, bytes) = put_object_inner(st.clone(), uri, headers, body).await;
    let err = resp.status().is_client_error() || resp.status().is_server_error();
    let mut g = g;
    g.bytes = bytes;
    g.error = err;
    g.finish();
    resp
}

async fn put_object_inner(st: Shared, uri: Uri, headers: HeaderMap, body: Body) -> HandlerResult {
    let data = match to_bytes(body, 512 * 1024 * 1024).await {
        Ok(b) => b.to_vec(),
        Err(e) => return (s3_error(400, "InvalidRequest", Some(&e.to_string())), 0),
    };
    let n = data.len() as u64;
    if let Err(r) = authorize(&st, "PUT", &uri, &headers, &data) {
        return (r, n);
    }
    let Some((bucket, key)) = extract_bucket_key(uri.path()) else {
        return (s3_error(400, "InvalidRequest", None), n);
    };
    if let Err((status, code)) = validate_object_name(&key) {
        return (s3_error(status, &code, Some(&key)), n);
    }
    let action = st.store.faults.match_rule("PUT", &key);
    apply_action_delay(&st, &action).await;
    if let Some(r) = action_status_response(&action, Some(&key)) {
        return (r, n);
    }
    let mut meta = BTreeMap::new();
    for (name, value) in headers.iter() {
        if let Some(k) = strip_meta_prefix(name.as_str()) {
            meta.insert(k, value.to_str().unwrap_or("").to_string());
        }
    }
    let stored_body = if action.as_ref().map(|a| a.zero_body).unwrap_or(false) {
        Vec::new()
    } else {
        data
    };
    let obj = st.store.put(&bucket, &key, stored_body, meta);
    let unreadable = action.as_ref().and_then(|a| a.unreadable_after_put_ms);
    st.store.faults.note_put(&key, unreadable);
    let resp = Response::builder()
        .status(200)
        .header("etag", format!("\"{}\"", obj.etag))
        .header("content-length", "0")
        .body(Body::empty())
        .unwrap();
    (resp, n)
}

#[derive(Debug, Deserialize, Default)]
struct DeleteXml {
    #[serde(rename = "Object", default)]
    objects: Vec<DeleteObjectXml>,
}

#[derive(Debug, Deserialize, Default)]
struct DeleteObjectXml {
    #[serde(rename = "Key", default)]
    key: String,
}

async fn delete_bucket_objects(
    State(st): State<Shared>,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let g = st.store.stats.begin("DELETE");
    let (resp, bytes) = delete_bucket_objects_inner(st.clone(), uri, headers, body).await;
    let err = resp.status().is_client_error() || resp.status().is_server_error();
    let mut g = g;
    g.bytes = bytes;
    g.error = err;
    g.finish();
    resp
}

async fn delete_bucket_objects_inner(
    st: Shared,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> HandlerResult {
    let data = match to_bytes(body, 64 * 1024 * 1024).await {
        Ok(b) => b.to_vec(),
        Err(_) => return (s3_error(400, "InvalidRequest", None), 0),
    };
    if let Err(r) = authorize(&st, "POST", &uri, &headers, &data) {
        return (r, 0);
    }
    let Some(bucket) = extract_bucket(uri.path()).map(|s| s.to_string()) else {
        return (s3_error(400, "InvalidRequest", None), 0);
    };
    let query = uri.query().unwrap_or("");
    if !query
        .split('&')
        .any(|p| p == "delete" || p.starts_with("delete="))
    {
        return (s3_error(400, "InvalidRequest", None), 0);
    }
    let has_checksum = headers.keys().any(|k| {
        k.as_str()
            .to_ascii_lowercase()
            .starts_with("x-amz-checksum-")
    }) || headers.contains_key("content-md5");
    if !has_checksum {
        return (s3_error(400, "InvalidRequest", None), 0);
    }
    let text = String::from_utf8_lossy(&data);
    let parsed: DeleteXml = match quick_xml::de::from_str(&text) {
        Ok(v) => v,
        Err(_) => return (s3_error(400, "InvalidRequest", None), 0),
    };
    let keys: Vec<String> = parsed.objects.into_iter().map(|o| o.key).collect();
    let first_key = keys.first().cloned().unwrap_or_default();
    let action = st.store.faults.match_rule("DELETE", &first_key);
    apply_action_delay(&st, &action).await;
    if let Some(r) = action_status_response(&action, None) {
        return (r, 0);
    }
    let deleted = st.store.delete(&bucket, &keys);
    let body_out = delete_result_xml(&deleted);
    (xml_response(200, body_out), deleted.len() as u64)
}

async fn list_bucket(State(st): State<Shared>, uri: Uri, headers: HeaderMap) -> Response {
    let g = st.store.stats.begin("LIST");
    let (resp, bytes) = list_bucket_inner(st.clone(), uri, headers).await;
    let err = resp.status().is_client_error() || resp.status().is_server_error();
    let mut g = g;
    g.bytes = bytes;
    g.error = err;
    g.finish();
    resp
}

async fn list_bucket_inner(st: Shared, uri: Uri, headers: HeaderMap) -> HandlerResult {
    if let Err(r) = authorize(&st, "GET", &uri, &headers, &[]) {
        return (r, 0);
    }
    let Some(bucket) = extract_bucket(uri.path()).map(|s| s.to_string()) else {
        return (s3_error(400, "InvalidRequest", None), 0);
    };
    let query = uri.query().unwrap_or("").to_string();
    let prefix = query_param(&query, "prefix").unwrap_or_default();
    let max_keys: usize = query_param(&query, "max-keys")
        .and_then(|s| s.parse().ok())
        .unwrap_or(1000);
    let token = query_param(&query, "continuation-token");
    let action = st.store.faults.match_rule("LIST", &prefix);
    apply_action_delay(&st, &action).await;
    if let Some(r) = action_status_response(&action, None) {
        return (r, 0);
    }
    let (entries, next) = st
        .store
        .memory
        .list_sync(&bucket, &prefix, token.as_deref(), max_keys);
    let rows: Vec<(String, u64, String)> = entries
        .iter()
        .map(|(k, o)| (k.clone(), o.body.len() as u64, o.etag.clone()))
        .collect();
    let body = list_xml(&bucket, &rows, next.as_deref(), &prefix, max_keys);
    let n = body.len() as u64;
    (xml_response(200, body), n)
}

// ---------- admin plane ----------

async fn healthz() -> Json<Value> {
    Json(json!({"status": "ok"}))
}

async fn reset(State(st): State<Shared>) -> Json<Value> {
    st.store.reset();
    Json(json!({"ok": true}))
}

async fn set_faults(State(st): State<Shared>, Json(doc): Json<FaultsDoc>) -> Json<Value> {
    let n = doc.rules.len();
    st.store.faults.set_rules(doc.rules);
    Json(json!({"ok": true, "count": n}))
}

async fn get_faults(State(st): State<Shared>) -> Json<Value> {
    Json(json!({"rules": st.store.faults.rules_json()}))
}

async fn clear_faults(State(st): State<Shared>) -> Json<Value> {
    st.store.faults.clear();
    Json(json!({"ok": true}))
}

#[derive(Debug, Deserialize)]
struct CrashReq {
    #[serde(default)]
    lose_last: usize,
}

async fn crash(State(st): State<Shared>, Json(req): Json<CrashReq>) -> Json<Value> {
    let lost = st.store.crash_lose_last(req.lose_last);
    Json(json!({"ok": true, "lost": lost}))
}

async fn get_usage(State(st): State<Shared>) -> Json<Value> {
    Json(json!({"ratio": st.store.usage()}))
}

#[derive(Debug, Deserialize)]
struct UsageReq {
    ratio: f64,
}

async fn set_usage(State(st): State<Shared>, Json(req): Json<UsageReq>) -> Json<Value> {
    st.store.set_usage(req.ratio);
    Json(json!({"ok": true, "ratio": req.ratio}))
}

async fn get_write_bytes(State(st): State<Shared>) -> Json<Value> {
    Json(json!({"data_units_written": st.store.write_bytes()}))
}

#[derive(Debug, Deserialize)]
struct WriteBytesReq {
    data_units_written: Vec<u64>,
}

async fn set_write_bytes(State(st): State<Shared>, Json(req): Json<WriteBytesReq>) -> Json<Value> {
    let n = req.data_units_written.len();
    st.store.set_write_bytes(req.data_units_written);
    Json(json!({"ok": true, "count": n}))
}

#[derive(Debug, Serialize)]
struct AdminObject {
    bucket: String,
    key: String,
    len: usize,
    etag: String,
    meta: BTreeMap<String, String>,
    body_b64: String,
}

async fn list_objects(
    State(st): State<Shared>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let prefix = q.get("prefix").cloned().unwrap_or_default();
    let bucket_filter = q.get("bucket").cloned();
    let snap = st.store.snapshot();
    let objects: Vec<AdminObject> = snap
        .objects
        .into_iter()
        .filter(|(b, k, _)| {
            k.starts_with(&prefix) && bucket_filter.as_ref().map(|bf| bf == b).unwrap_or(true)
        })
        .map(|(b, k, o)| AdminObject {
            bucket: b,
            key: k,
            len: o.body.len(),
            etag: o.etag,
            meta: o.meta,
            body_b64: base64::engine::general_purpose::STANDARD.encode(&o.body),
        })
        .collect();
    Json(json!({"objects": objects}))
}

async fn get_admin_object(
    State(st): State<Shared>,
    uri: Uri,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let prefix = "/_mock/objects/";
    let raw = uri.path().strip_prefix(prefix).unwrap_or("");
    let key = sigv4::percent_decode(raw);
    let bucket = q.get("bucket").cloned();
    let snap = st.store.snapshot();
    for (b, k, o) in snap.objects {
        if k == key && bucket.as_ref().map(|bf| bf == &b).unwrap_or(true) {
            return Json(AdminObject {
                bucket: b,
                key: k,
                len: o.body.len(),
                etag: o.etag,
                meta: o.meta,
                body_b64: base64::engine::general_purpose::STANDARD.encode(&o.body),
            })
            .into_response();
        }
    }
    s3_error(404, "NoSuchKey", Some(&key))
}

async fn stats(State(st): State<Shared>) -> Json<Value> {
    Json(serde_json::to_value(st.store.stats.snapshot()).unwrap())
}

async fn get_snapshot(State(st): State<Shared>) -> Json<MemorySnapshot> {
    Json(st.store.snapshot())
}

async fn put_snapshot(State(st): State<Shared>, Json(snap): Json<MemorySnapshot>) -> Json<Value> {
    let n = snap.objects.len();
    st.store.import_snapshot(&snap);
    Json(json!({"ok": true, "objects": n}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Method, Request};
    use http_body_util::BodyExt;
    use kvs3_common::s3::sigv4::{amz_date_from_epoch, epoch_now, sign_request};
    use tower::ServiceExt;

    use crate::faults::FaultEngine;
    use crate::{TEST_ACCESS_KEY, TEST_SECRET_KEY};

    fn build_app(no_sigv4: bool, dir: Option<std::path::PathBuf>) -> (Router, Arc<MockStore>) {
        let faults = Arc::new(FaultEngine::new());
        let store = Arc::new(MockStore::new(dir, faults));
        let creds = Credentials {
            access_key_id: TEST_ACCESS_KEY.into(),
            secret_access_key: TEST_SECRET_KEY.into(),
            session_token: None,
        };
        let state = Arc::new(AppState::new(
            store.clone(),
            no_sigv4,
            creds,
            "us-east-1".into(),
        ));
        (router(state), store)
    }

    fn creds() -> Credentials {
        Credentials {
            access_key_id: TEST_ACCESS_KEY.into(),
            secret_access_key: TEST_SECRET_KEY.into(),
            session_token: None,
        }
    }

    fn signed_headers(
        method: &str,
        path_with_query: &str,
        body: &[u8],
        extra: BTreeMap<String, String>,
    ) -> HeaderMap {
        let (path, query) = match path_with_query.split_once('?') {
            Some((p, q)) => (p, q),
            None => (path_with_query, ""),
        };
        let mut h = extra;
        h.insert("host".into(), "127.0.0.1:9100".into());
        h.insert("x-amz-content-sha256".into(), "UNSIGNED-PAYLOAD".into());
        let amz = amz_date_from_epoch(epoch_now());
        sign_request(
            method,
            path,
            query,
            &mut h,
            "UNSIGNED-PAYLOAD",
            &creds(),
            "us-east-1",
            "s3",
            &amz,
        );
        let _ = body;
        let mut hm = HeaderMap::new();
        for (k, v) in h {
            hm.insert(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                v.parse().unwrap(),
            );
        }
        hm
    }

    async fn call(
        app: &Router,
        method: &str,
        path: &str,
        headers: HeaderMap,
        body: Vec<u8>,
    ) -> (u16, HeaderMap, Vec<u8>) {
        let req = Request::builder()
            .method(Method::from_bytes(method.as_bytes()).unwrap())
            .uri(path)
            .body(Body::from(body))
            .unwrap();
        let (mut parts, b) = req.into_parts();
        parts.headers = headers;
        let resp = app
            .clone()
            .oneshot(Request::from_parts(parts, b))
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let hdrs = resp.headers().clone();
        let bytes = resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec();
        (status, hdrs, bytes)
    }

    fn json_headers() -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("content-type", "application/json".parse().unwrap());
        h
    }

    async fn admin(app: &Router, method: &str, path: &str, body: Option<&str>) -> (u16, Vec<u8>) {
        let (s, _, b) = call(
            app,
            method,
            path,
            json_headers(),
            body.map(|x| x.as_bytes().to_vec()).unwrap_or_default(),
        )
        .await;
        (s, b)
    }

    #[tokio::test]
    async fn ms01_sigv4_verification() {
        let (app, _) = build_app(false, None);
        let h = signed_headers("PUT", "/kv/obj", b"hello", BTreeMap::new());
        let (s, _, _) = call(&app, "PUT", "/kv/obj", h, b"hello".to_vec()).await;
        assert_eq!(s, 200);
        let mut h = signed_headers("GET", "/kv/obj", b"", BTreeMap::new());
        h.insert("x-amz-date", "20130101T000000Z".parse().unwrap());
        let (s, _, b) = call(&app, "GET", "/kv/obj", h, vec![]).await;
        assert_eq!(s, 403);
        assert!(String::from_utf8_lossy(&b).contains("AccessDenied"));
        let (s, _, _) = call(&app, "GET", "/kv/obj", HeaderMap::new(), vec![]).await;
        assert_eq!(s, 403);
        let (app2, _) = build_app(true, None);
        let (s, _, _) = call(&app2, "PUT", "/kv/obj", HeaderMap::new(), b"x".to_vec()).await;
        assert_eq!(s, 200);
    }

    #[tokio::test]
    async fn ms02_key_name_validation() {
        let (app, _) = build_app(true, None);
        let (s, _, b) = call(&app, "PUT", "/b//bad//key", HeaderMap::new(), b"x".to_vec()).await;
        assert_eq!(s, 400);
        assert_eq!(
            String::from_utf8_lossy(&b),
            crate::rustfs_rules::SAMPLE_BAD_NAME_BODY
        );
        let (s, _, _) = call(&app, "GET", "/b/a//b", HeaderMap::new(), vec![]).await;
        assert_eq!(s, 400);
        let (s, _, _) = call(&app, "GET", "/b//nolonger", HeaderMap::new(), vec![]).await;
        assert_eq!(s, 400);
    }

    #[tokio::test]
    async fn ms03_fixed_length_and_metadata_echo() {
        let (app, _) = build_app(true, None);
        let mut eh = HeaderMap::new();
        eh.insert("x-amz-meta-kv-ns", "ns1".parse().unwrap());
        eh.insert("x-amz-meta-kv-key", "ab-g0".parse().unwrap());
        let (s, rh, _) = call(
            &app,
            "PUT",
            "/bucket/kv/ns/a/b/ab-g0.kv",
            eh,
            b"hello".to_vec(),
        )
        .await;
        assert_eq!(s, 200);
        assert!(rh.get("etag").is_some());
        let (s, rh, b) = call(
            &app,
            "GET",
            "/bucket/kv/ns/a/b/ab-g0.kv",
            HeaderMap::new(),
            vec![],
        )
        .await;
        assert_eq!(s, 200);
        assert_eq!(b, b"hello");
        assert_eq!(rh.get("content-length").unwrap(), "5");
        assert_eq!(rh.get("x-amz-meta-kv-ns").unwrap(), "ns1");
        assert_eq!(rh.get("x-amz-meta-kv-key").unwrap(), "ab-g0");
        let (s, rh, b) = call(
            &app,
            "HEAD",
            "/bucket/kv/ns/a/b/ab-g0.kv",
            HeaderMap::new(),
            vec![],
        )
        .await;
        assert_eq!(s, 200);
        assert!(b.is_empty());
        assert_eq!(rh.get("content-length").unwrap(), "5");
        assert_eq!(rh.get("x-amz-meta-kv-ns").unwrap(), "ns1");
        let (s, _, b) = call(
            &app,
            "GET",
            "/bucket/kv/ns/a/b/k.kv",
            HeaderMap::new(),
            vec![],
        )
        .await;
        assert_eq!(s, 404);
        assert_eq!(
            String::from_utf8_lossy(&b),
            crate::rustfs_rules::SAMPLE_404_BODY
        );
    }

    #[tokio::test]
    async fn ms04_fault_rules_and_admin() {
        let (app, store) = build_app(true, None);
        let (s, _, _) = call(
            &app,
            "PUT",
            "/b/kv/a",
            HeaderMap::new(),
            b"abcdefgh".to_vec(),
        )
        .await;
        assert_eq!(s, 200);
        let rules = r#"{"rules":[{"id":"e1","op":"GET","key":"kv/a","status":404,"code":"NoSuchKey","times":1}]}"#;
        assert_eq!(
            admin(&app, "POST", "/_mock/faults", Some(rules)).await.0,
            200
        );
        assert_eq!(
            call(&app, "GET", "/b/kv/a", HeaderMap::new(), vec![])
                .await
                .0,
            404
        );
        let (s, _, b) = call(&app, "GET", "/b/kv/a", HeaderMap::new(), vec![]).await;
        assert_eq!(s, 200);
        assert_eq!(b, b"abcdefgh");
        let (s, _, b) = call(&app, "GET", "/_mock/faults", HeaderMap::new(), vec![]).await;
        assert_eq!(s, 200);
        assert!(std::str::from_utf8(&b).unwrap().contains("e1"));
        let rules = r#"{"rules":[
            {"id":"m","op":"GET","key":"kv/a","meta_override":{"kv-xxh3":"0000000000000000"}},
            {"id":"c","op":"GET","key":"kv/a","corrupt_at":0,"times":1},
            {"id":"ch","op":"HEAD","key":"kv/a","chunked":true}
        ]}"#;
        admin(&app, "POST", "/_mock/faults", Some(rules)).await;
        let (s, rh, b) = call(&app, "GET", "/b/kv/a", HeaderMap::new(), vec![]).await;
        assert_eq!(s, 200);
        assert_eq!(rh.get("x-amz-meta-kv-xxh3").unwrap(), "0000000000000000");
        assert_eq!(b[0], b'a' ^ 0xFF);
        let (_, _, b2) = call(&app, "GET", "/b/kv/a", HeaderMap::new(), vec![]).await;
        assert_eq!(b2, b"abcdefgh");
        let rules = r#"{"rules":[{"id":"ch","op":"GET","key":"kv/a","chunked":true}]}"#;
        admin(&app, "POST", "/_mock/faults", Some(rules)).await;
        let (s, rh, b) = call(&app, "GET", "/b/kv/a", HeaderMap::new(), vec![]).await;
        assert_eq!(s, 200);
        assert_eq!(rh.get("transfer-encoding").unwrap(), "chunked");
        assert_eq!(b, b"abcdefgh");
        let rules = r#"{"rules":[{"id":"t","op":"GET","key":"kv/a","truncate_bytes":3}]}"#;
        admin(&app, "POST", "/_mock/faults", Some(rules)).await;
        let (s, rh, b) = call(&app, "GET", "/b/kv/a", HeaderMap::new(), vec![]).await;
        assert_eq!(s, 200);
        assert_eq!(rh.get("content-length").unwrap(), "8");
        assert_eq!(b, b"abc");
        let rules = r#"{"rules":[{"id":"d","op":"GET","key":"kv/a","drop_after_bytes":2}]}"#;
        admin(&app, "POST", "/_mock/faults", Some(rules)).await;
        let (s, _, b) = call(&app, "GET", "/b/kv/a", HeaderMap::new(), vec![]).await;
        assert_eq!(s, 200);
        assert_eq!(b, b"ab");
        let rules = r#"{"rules":[{"id":"z","op":"PUT","key":"kv/z","zero_body":true}]}"#;
        admin(&app, "POST", "/_mock/faults", Some(rules)).await;
        let (s, _, _) = call(&app, "PUT", "/b/kv/z", HeaderMap::new(), b"data".to_vec()).await;
        assert_eq!(s, 200);
        admin(&app, "DELETE", "/_mock/faults", None).await;
        let (s, rh, b) = call(&app, "GET", "/b/kv/z", HeaderMap::new(), vec![]).await;
        assert_eq!(s, 200);
        assert_eq!(rh.get("content-length").unwrap(), "0");
        assert!(b.is_empty());
        let rules =
            r#"{"rules":[{"id":"r","op":"PUT","key":"kv/u","unreadable_after_put_ms":50}]}"#;
        admin(&app, "POST", "/_mock/faults", Some(rules)).await;
        let (s, _, _) = call(&app, "PUT", "/b/kv/u", HeaderMap::new(), b"data".to_vec()).await;
        assert_eq!(s, 200);
        assert_eq!(
            call(&app, "GET", "/b/kv/u", HeaderMap::new(), vec![])
                .await
                .0,
            503
        );
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        assert_eq!(
            call(&app, "GET", "/b/kv/u", HeaderMap::new(), vec![])
                .await
                .0,
            200
        );
        let rules = r#"{"rules":[{"id":"p","op":"PUT","key":"kv/s","status":503,"code":"SlowDown","times":1}]}"#;
        admin(&app, "POST", "/_mock/faults", Some(rules)).await;
        assert_eq!(
            call(&app, "PUT", "/b/kv/s", HeaderMap::new(), b"x".to_vec())
                .await
                .0,
            503
        );
        assert_eq!(
            call(&app, "PUT", "/b/kv/s", HeaderMap::new(), b"x".to_vec())
                .await
                .0,
            200
        );
        let rules = r#"{"rules":[
            {"id":"pfx","op":"GET","key_prefix":"kv/","status":500,"probability":0.0},
            {"id":"dly","op":"GET","key":"kv/a","delay_ms":1,"jitter_ms":1,"hang_ms":0}
        ]}"#;
        admin(&app, "POST", "/_mock/faults", Some(rules)).await;
        assert_eq!(
            call(&app, "GET", "/b/kv/a", HeaderMap::new(), vec![])
                .await
                .0,
            200
        );
        assert_eq!(
            call(&app, "GET", "/_mock/healthz", HeaderMap::new(), vec![])
                .await
                .0,
            200
        );
        let (s, _, b) = call(
            &app,
            "GET",
            "/_mock/objects?prefix=kv/a",
            HeaderMap::new(),
            vec![],
        )
        .await;
        assert_eq!(s, 200);
        let v: Value = serde_json::from_slice(&b).unwrap();
        assert_eq!(v["objects"].as_array().unwrap().len(), 1);
        let (s, _, b) = call(
            &app,
            "GET",
            "/_mock/objects/kv/a?bucket=b",
            HeaderMap::new(),
            vec![],
        )
        .await;
        assert_eq!(s, 200);
        let v: Value = serde_json::from_slice(&b).unwrap();
        assert_eq!(v["key"], "kv/a");
        assert_eq!(v["len"], 8);
        assert_eq!(
            call(
                &app,
                "GET",
                "/_mock/objects/missing",
                HeaderMap::new(),
                vec![]
            )
            .await
            .0,
            404
        );
        assert_eq!(
            admin(&app, "PUT", "/_mock/usage", Some(r#"{"ratio":0.93}"#))
                .await
                .0,
            200
        );
        let (_, _, b) = call(&app, "GET", "/_mock/usage", HeaderMap::new(), vec![]).await;
        assert_eq!(serde_json::from_slice::<Value>(&b).unwrap()["ratio"], 0.93);
        assert_eq!(
            admin(
                &app,
                "PUT",
                "/_mock/write_bytes",
                Some(r#"{"data_units_written":[1,2,3]}"#)
            )
            .await
            .0,
            200
        );
        let (_, _, b) = call(&app, "GET", "/_mock/write_bytes", HeaderMap::new(), vec![]).await;
        assert_eq!(
            serde_json::from_slice::<Value>(&b).unwrap()["data_units_written"],
            json!([1, 2, 3])
        );
        let (_, _, b) = call(&app, "GET", "/_mock/stats", HeaderMap::new(), vec![]).await;
        let v: Value = serde_json::from_slice(&b).unwrap();
        assert!(v["ops"]["GET"]["count"].as_u64().unwrap() > 0);
        let (_, _, b) = call(&app, "GET", "/_mock/snapshot", HeaderMap::new(), vec![]).await;
        let snap: kvs3_common::s3::memory::MemorySnapshot = serde_json::from_slice(&b).unwrap();
        assert!(snap.objects.len() >= 2);
        assert_eq!(
            call(
                &app,
                "POST",
                "/_mock/crash",
                json_headers(),
                br#"{"lose_last":1}"#.to_vec()
            )
            .await
            .0,
            200
        );
        assert_eq!(
            admin(
                &app,
                "PUT",
                "/_mock/snapshot",
                Some(&String::from_utf8(b).unwrap())
            )
            .await
            .0,
            200
        );
        assert!(store.get("b", "kv/a").is_some());
        assert_eq!(admin(&app, "POST", "/_mock/reset", None).await.0, 200);
        assert_eq!(store.snapshot().objects.len(), 0);
    }

    #[tokio::test]
    async fn list_and_delete_objects_checksum_rules() {
        let (app, _) = build_app(true, None);
        for k in ["kv/a", "kv/b", "kv/c"] {
            let (s, _, _) = call(
                &app,
                "PUT",
                &format!("/bucket/{k}"),
                HeaderMap::new(),
                b"1234".to_vec(),
            )
            .await;
            assert_eq!(s, 200);
        }
        let (s, _, b) = call(
            &app,
            "GET",
            "/bucket?list-type=2&prefix=kv%2F&max-keys=2",
            HeaderMap::new(),
            vec![],
        )
        .await;
        assert_eq!(s, 200);
        let xml = String::from_utf8_lossy(&b).to_string();
        assert!(xml.contains("<Key>kv/a</Key>"));
        assert!(xml.contains("<Key>kv/b</Key>"));
        assert!(xml.contains("<NextContinuationToken>kv/b</NextContinuationToken>"));
        let (s, _, b) = call(
            &app,
            "GET",
            "/bucket?list-type=2&prefix=kv%2F&continuation-token=kv%2Fb",
            HeaderMap::new(),
            vec![],
        )
        .await;
        assert_eq!(s, 200);
        let xml = String::from_utf8_lossy(&b).to_string();
        assert!(xml.contains("<Key>kv/c</Key>"));
        assert!(!xml.contains("NextContinuationToken"));
        let body = b"<Delete><Object><Key>kv/a</Key></Object></Delete>".to_vec();
        let (s, _, b) = call(
            &app,
            "POST",
            "/bucket?delete=",
            HeaderMap::new(),
            body.clone(),
        )
        .await;
        assert_eq!(s, 400);
        assert!(String::from_utf8_lossy(&b).contains("InvalidRequest"));
        let mut h = HeaderMap::new();
        h.insert("content-md5", "abc".parse().unwrap());
        assert_eq!(
            call(&app, "POST", "/bucket?delete=", h, b"not-xml".to_vec())
                .await
                .0,
            400
        );
        let mut h = HeaderMap::new();
        h.insert("content-md5", "abc".parse().unwrap());
        let (s, _, b) = call(&app, "POST", "/bucket?delete=", h, body).await;
        assert_eq!(s, 200);
        assert!(String::from_utf8_lossy(&b).contains("<Deleted><Key>kv/a</Key></Deleted>"));
        assert_eq!(
            call(&app, "POST", "/bucket", HeaderMap::new(), vec![])
                .await
                .0,
            400
        );
        assert_eq!(
            call(&app, "GET", "/bucket", HeaderMap::new(), vec![])
                .await
                .0,
            200
        );
    }

    #[tokio::test]
    async fn ms05_persistence_across_restart_and_crash() {
        let dir = std::env::temp_dir().join(format!("mocks3-api-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (app, store) = build_app(true, Some(dir.clone()));
        assert_eq!(
            call(&app, "PUT", "/b/kv/k1", HeaderMap::new(), b"1".to_vec())
                .await
                .0,
            200
        );
        assert_eq!(
            call(&app, "PUT", "/b/kv/k2", HeaderMap::new(), b"2".to_vec())
                .await
                .0,
            200
        );
        assert_eq!(
            call(
                &app,
                "POST",
                "/_mock/crash",
                json_headers(),
                br#"{"lose_last":1}"#.to_vec()
            )
            .await
            .0,
            200
        );
        assert!(store.get("b", "kv/k1").is_some());
        assert!(store.get("b", "kv/k2").is_none());
        let (app2, store2) = build_app(true, Some(dir.clone()));
        let (s, _, b) = call(&app2, "GET", "/b/kv/k1", HeaderMap::new(), vec![]).await;
        assert_eq!(s, 200);
        assert_eq!(b, b"1");
        assert_eq!(
            call(&app2, "GET", "/b/kv/k2", HeaderMap::new(), vec![])
                .await
                .0,
            404
        );
        assert_eq!(store2.get("b", "kv/k1").unwrap().body, b"1");
        let _ = std::fs::remove_dir_all(&dir);
        let (app3, _) = build_app(false, None);
        let h = signed_headers("PUT", "/b/kv/signed", b"xyz", BTreeMap::new());
        assert_eq!(
            call(&app3, "PUT", "/b/kv/signed", h, b"xyz".to_vec())
                .await
                .0,
            200
        );
        let h = signed_headers("GET", "/b?list-type=2&prefix=kv%2F", b"", BTreeMap::new());
        let (s, _, b) = call(&app3, "GET", "/b?list-type=2&prefix=kv%2F", h, vec![]).await;
        assert_eq!(s, 200);
        assert!(String::from_utf8_lossy(&b).contains("kv/signed"));
        let h = signed_headers("HEAD", "/b/kv/signed", b"", BTreeMap::new());
        assert_eq!(call(&app3, "HEAD", "/b/kv/signed", h, vec![]).await.0, 200);
        let (s, _, _) = call(&app3, "GET", "/_mock/unknown", HeaderMap::new(), vec![]).await;
        assert!(s == 403 || s == 404);
    }

    #[tokio::test]
    async fn list_requires_auth_when_enabled() {
        let (app, _) = build_app(false, None);
        assert_eq!(
            call(&app, "GET", "/b?list-type=2", HeaderMap::new(), vec![])
                .await
                .0,
            403
        );
        assert_eq!(
            call(&app, "POST", "/b?delete=", HeaderMap::new(), vec![])
                .await
                .0,
            403
        );
        let h = signed_headers("GET", "/b/kv/missing", b"", BTreeMap::new());
        assert_eq!(call(&app, "GET", "/b/kv/missing", h, vec![]).await.0, 404);
    }

    fn range_headers(range: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("range", range.parse().unwrap());
        h
    }

    #[tokio::test]
    async fn range_get_206_416_and_signed_range() {
        let (app, _) = build_app(true, None);
        let mut eh = HeaderMap::new();
        eh.insert("x-amz-meta-kv-ns", "ns1".parse().unwrap());
        let (s, _, _) = call(
            &app,
            "PUT",
            "/bucket/kv/ns/a/b/ab-g0.kv",
            eh,
            b"0123456789".to_vec(),
        )
        .await;
        assert_eq!(s, 200);
        // Plain GET unchanged.
        let (s, rh, b) = call(
            &app,
            "GET",
            "/bucket/kv/ns/a/b/ab-g0.kv",
            HeaderMap::new(),
            vec![],
        )
        .await;
        assert_eq!(s, 200);
        assert_eq!(b, b"0123456789");
        assert_eq!(rh.get("content-length").unwrap(), "10");
        assert!(rh.get("content-range").is_none());
        // 206 Partial Content with Content-Range and meta/ETag preserved.
        let (s, rh, b) = call(
            &app,
            "GET",
            "/bucket/kv/ns/a/b/ab-g0.kv",
            range_headers("bytes=2-5"),
            vec![],
        )
        .await;
        assert_eq!(s, 206);
        assert_eq!(b, b"2345");
        assert_eq!(rh.get("content-length").unwrap(), "4");
        assert_eq!(rh.get("content-range").unwrap(), "bytes 2-5/10");
        assert!(rh.get("etag").is_some());
        assert_eq!(rh.get("x-amz-meta-kv-ns").unwrap(), "ns1");
        // Open-ended and suffix ranges are clamped to the object length.
        let (s, rh, b) = call(
            &app,
            "GET",
            "/bucket/kv/ns/a/b/ab-g0.kv",
            range_headers("bytes=7-"),
            vec![],
        )
        .await;
        assert_eq!(s, 206);
        assert_eq!(b, b"789");
        assert_eq!(rh.get("content-range").unwrap(), "bytes 7-9/10");
        let (s, rh, b) = call(
            &app,
            "GET",
            "/bucket/kv/ns/a/b/ab-g0.kv",
            range_headers("bytes=-3"),
            vec![],
        )
        .await;
        assert_eq!(s, 206);
        assert_eq!(b, b"789");
        assert_eq!(rh.get("content-range").unwrap(), "bytes 7-9/10");
        // Unsatisfiable/malformed ranges -> 416 with Content-Range */total.
        for bad in ["bytes=20-30", "bytes=5-2", "bytes=abc", "bytes=0-1,3-4"] {
            let (s, rh, _b) = call(
                &app,
                "GET",
                "/bucket/kv/ns/a/b/ab-g0.kv",
                range_headers(bad),
                vec![],
            )
            .await;
            assert_eq!(s, 416, "range {bad}");
            assert_eq!(rh.get("content-range").unwrap(), "bytes */10");
        }
        // Signed GET carrying Range header verifies and returns 206.
        let (app2, _) = build_app(false, None);
        let h = signed_headers("PUT", "/b/kv/obj", b"abcdef", BTreeMap::new());
        assert_eq!(
            call(&app2, "PUT", "/b/kv/obj", h, b"abcdef".to_vec())
                .await
                .0,
            200
        );
        let mut extra = BTreeMap::new();
        extra.insert("range".to_string(), "bytes=1-3".to_string());
        let h = signed_headers("GET", "/b/kv/obj", b"", extra);
        let (s, rh, b) = call(&app2, "GET", "/b/kv/obj", h, vec![]).await;
        assert_eq!(s, 206);
        assert_eq!(b, b"bcd");
        assert_eq!(rh.get("content-range").unwrap(), "bytes 1-3/6");
        // Tampered signed Range value fails signature verification.
        let mut extra = BTreeMap::new();
        extra.insert("range".to_string(), "bytes=1-3".to_string());
        let mut h = signed_headers("GET", "/b/kv/obj", b"", extra);
        h.insert("range", "bytes=0-1".parse().unwrap());
        let (s, _, _) = call(&app2, "GET", "/b/kv/obj", h, vec![]).await;
        assert_eq!(s, 403);
    }
}
