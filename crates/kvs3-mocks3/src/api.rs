use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::{to_bytes, Body, Bytes};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Request, Uri};
use axum::middleware::{from_fn, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use kvs3_common::s3::memory::{md5_hex, MemorySnapshot};
use kvs3_common::s3::sigv4::{self, verify_request, Credentials};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::faults::{FaultAction, FaultsDoc};
use crate::iam::{Account, Auth};
use crate::rdma_sim::{self, Behavior, RdmaSim, RdmaSimDoc};
use crate::rustfs_rules::{
    delete_result_xml_entries, error_code_for_status, error_message, error_xml, strip_meta_prefix,
    validate_object_name, DeleteError,
};
use crate::store::{CondFail, MockStore, Upload};

pub struct AppState {
    pub store: Arc<MockStore>,
    pub no_sigv4: bool,
    pub auth: Auth,
    pub region: String,
    pub read_permits: usize,
    primary_permits: Option<Arc<Semaphore>>,
    degraded_permits: Option<Arc<Semaphore>>,
    pub rdma_sim: Arc<RdmaSim>,
}

pub type Shared = Arc<AppState>;

static REQUEST_SEQ: AtomicU64 = AtomicU64::new(1);

tokio::task_local! {
    static REQUEST_ID: String;
}

fn current_request_id() -> String {
    REQUEST_ID
        .try_with(|id| id.clone())
        .unwrap_or_else(|_| "mocks3".to_string())
}

fn next_request_id() -> String {
    let n = REQUEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    format!("{:016x}{:08x}", t, n)
}

async fn add_request_id(mut req: Request<Body>, next: Next) -> Response {
    let id = next_request_id();
    req.extensions_mut().insert(RequestId(id.clone()));
    let mut resp = REQUEST_ID.scope(id.clone(), next.run(req)).await;
    if let Ok(v) = id.parse() {
        resp.headers_mut().insert("x-amz-request-id", v);
    }
    resp
}

#[derive(Clone)]
struct RequestId(String);

impl AppState {
    pub fn new(store: Arc<MockStore>, no_sigv4: bool, creds: Credentials, region: String) -> Self {
        Self::with_auth(
            store,
            no_sigv4,
            Auth::legacy(&creds.access_key_id, &creds.secret_access_key),
            region,
        )
    }

    pub fn with_auth(store: Arc<MockStore>, no_sigv4: bool, auth: Auth, region: String) -> Self {
        Self {
            store,
            no_sigv4,
            auth,
            region,
            read_permits: 0,
            primary_permits: None,
            degraded_permits: None,
            rdma_sim: Arc::new(RdmaSim::new()),
        }
    }

    pub fn with_permits(mut self, read_permits: usize) -> Self {
        self.read_permits = read_permits;
        if read_permits > 0 {
            self.primary_permits = Some(Arc::new(Semaphore::new(read_permits)));
            self.degraded_permits = Some(Arc::new(Semaphore::new(read_permits)));
        }
        self
    }
}

pub fn router(state: Shared) -> Router {
    Router::new()
        .route("/_mock/healthz", get(healthz))
        .route("/_mock/reset", post(reset))
        .route(
            "/_mock/buckets",
            get(list_buckets).post(create_bucket_admin),
        )
        .route(
            "/_mock/faults",
            get(get_faults).post(set_faults).delete(clear_faults),
        )
        .route(
            "/_mock/rdma_sim",
            get(get_rdma_sim).post(set_rdma_sim).delete(clear_rdma_sim),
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
        .route(
            "/{bucket}",
            get(list_bucket)
                .head(head_bucket)
                .put(create_bucket)
                .delete(delete_bucket)
                .post(delete_bucket_objects),
        )
        .route(
            "/{bucket}/{*key}",
            get(get_object)
                .head(head_object)
                .put(put_object)
                .post(multipart_post)
                .delete(delete_object_or_abort),
        )
        .layer(from_fn(add_request_id))
        .with_state(state)
}

// ---------- authz helpers ----------

fn arn_bucket(bucket: &str) -> String {
    format!("arn:aws:s3:::{bucket}")
}

fn arn_object(bucket: &str, key: &str) -> String {
    format!("arn:aws:s3:::{bucket}/{key}")
}

fn credential_access_key(headers: &HeaderMap) -> Option<String> {
    let auth = headers.get("authorization")?.to_str().ok()?;
    let rest = auth.split("Credential=").nth(1)?;
    let ak = rest.split('/').next()?.trim();
    if ak.is_empty() {
        None
    } else {
        Some(ak.to_string())
    }
}

fn can(state: &AppState, account: Option<&Account>, action: &str, arn: &str) -> bool {
    state.auth.allows(account, action, arn)
}

fn denied() -> Response {
    s3_error(403, "AccessDenied", None)
}

fn missing_key(state: &AppState, account: Option<&Account>, bucket: &str, key: &str) -> Response {
    if state
        .auth
        .allows(account, "s3:ListBucket", &arn_bucket(bucket))
    {
        s3_error(404, "NoSuchKey", Some(key))
    } else {
        denied()
    }
}

fn bucket_missing(state: &AppState, bucket: &str) -> Option<Response> {
    if state.store.bucket_exists(bucket) {
        None
    } else {
        Some(s3_error(404, "NoSuchBucket", None))
    }
}

fn read_permits_enabled(state: &AppState) -> bool {
    state.read_permits > 0
}

async fn acquire_read_permit(state: &AppState) -> Result<Option<OwnedSemaphorePermit>, Response> {
    if !read_permits_enabled(state) {
        return Ok(None);
    }
    let primary = state.primary_permits.as_ref().unwrap().clone();
    if let Ok(p) = primary.clone().try_acquire_owned() {
        return Ok(Some(p));
    }
    if let Ok(Ok(p)) =
        tokio::time::timeout(Duration::from_secs(5), primary.clone().acquire_owned()).await
    {
        return Ok(Some(p));
    }
    let degraded = state.degraded_permits.as_ref().unwrap().clone();
    match degraded.try_acquire_owned() {
        Ok(p) => Ok(Some(p)),
        Err(_) => Err(s3_error(503, "SlowDown", None)),
    }
}

fn body_with_permit(body: Vec<u8>, permit: Option<OwnedSemaphorePermit>) -> Body {
    body_with_bytes_permit(Bytes::from(body), permit)
}

fn body_with_bytes_permit(bytes: Bytes, permit: Option<OwnedSemaphorePermit>) -> Body {
    match permit {
        None => Body::from(bytes),
        Some(p) => {
            let stream = futures::stream::once(async move {
                let _permit = p;
                Ok::<Bytes, std::io::Error>(bytes)
            });
            Body::from_stream(stream)
        }
    }
}

/// Zero-copy owner for a slice of a shared object body (`Bytes::from_owner`).
struct BodyOwner {
    obj: Arc<kvs3_common::s3::memory::StoredObject>,
    start: usize,
    len: usize,
}

impl AsRef<[u8]> for BodyOwner {
    fn as_ref(&self) -> &[u8] {
        &self.obj.body[self.start..self.start + self.len]
    }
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
    let rid = current_request_id();
    xml_response(status, error_xml(code, &msg, key, &rid))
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
    Some((sigv4::percent_decode(bucket), sigv4::percent_decode(key)))
}

fn authorize<'a>(
    state: &'a AppState,
    method: &str,
    uri: &Uri,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<Option<&'a Account>, Response> {
    if state.no_sigv4 {
        return Ok(None);
    }
    let hmap = headers_map(headers);
    let raw_path = sigv4::percent_decode(uri.path());
    let query = uri.query().unwrap_or("");
    let ak = credential_access_key(headers).ok_or_else(denied)?;
    let account = state.auth.find(&ak).ok_or_else(denied)?;
    let creds = Credentials {
        access_key_id: account.access_key.clone(),
        secret_access_key: account.secret_key.clone(),
        session_token: None,
    };
    match verify_request(
        method,
        &raw_path,
        query,
        &hmap,
        body,
        &creds,
        &state.region,
        sigv4::epoch_now(),
        900,
    ) {
        Ok(_) => Ok(Some(account)),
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

fn parse_conditions(headers: &HeaderMap) -> Result<(Option<String>, bool), Response> {
    let if_match = headers
        .get("if-match")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let if_none = headers
        .get("if-none-match")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let if_none_star = match if_none.as_deref() {
        None => false,
        Some("*") => true,
        Some(_) => {
            return Err(s3_error(501, "NotImplemented", None));
        }
    };
    Ok((if_match, if_none_star))
}

fn cond_fail_response(fail: CondFail, key: &str) -> Response {
    match fail {
        CondFail::NoSuchKey => s3_error(404, "NoSuchKey", Some(key)),
        CondFail::Precondition => s3_error(412, "PreconditionFailed", Some(key)),
    }
}

/// Parse a single `Range: bytes=A-B` header against `total`.
/// RustFS ignores malformed or multi-range headers and serves the whole object;
/// syntactically valid but unsatisfiable ranges return 416.
fn parse_range_header(value: &str, total: usize) -> Result<Option<(usize, usize)>, ()> {
    let s = value.trim();
    let rest = match s.get(..6) {
        Some(prefix) if prefix.eq_ignore_ascii_case("bytes=") => s[6..].trim(),
        _ => return Ok(None),
    };
    if rest.contains(',') {
        return Ok(None);
    }
    let Some((a, b)) = rest.split_once('-') else {
        return Ok(None);
    };
    let a = a.trim();
    let b = b.trim();
    let parsed: Result<(Option<usize>, Option<usize>), ()> = (|| {
        let start = if a.is_empty() {
            None
        } else {
            Some(a.parse::<usize>().map_err(|_| ())?)
        };
        let end = if b.is_empty() {
            None
        } else {
            Some(b.parse::<usize>().map_err(|_| ())?)
        };
        if start.is_none() && end.is_none() {
            return Err(());
        }
        Ok((start, end))
    })();
    let (start, end) = match parsed {
        Ok(v) => v,
        Err(()) => return Ok(None),
    };
    if total == 0 {
        return Err(());
    }
    if let Some(start) = start {
        if start >= total {
            return Err(());
        }
        let end = match end {
            Some(e) => {
                if e < start {
                    return Ok(None);
                }
                e.min(total - 1)
            }
            None => total - 1,
        };
        return Ok(Some((start, end)));
    }
    let n = end.unwrap_or(0);
    if n == 0 {
        return Ok(None);
    }
    let start = total.saturating_sub(n);
    Ok(Some((start, total - 1)))
}

fn object_response_headers(meta: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut h = BTreeMap::new();
    h.insert("content-type".into(), "application/octet-stream".into());
    for (k, v) in meta {
        h.insert(format!("x-amz-meta-{k}"), v.clone());
    }
    h
}

fn rdma_get_response(mut hdrs: BTreeMap<String, String>, bytes: usize) -> Response {
    hdrs.remove("content-range");
    hdrs.remove("transfer-encoding");
    hdrs.insert("content-length".into(), "0".into());
    hdrs.extend(rdma_sim::rdma_reply_headers(bytes));
    let mut builder = Response::builder().status(200);
    for (k, v) in &hdrs {
        builder = builder.header(k, v);
    }
    builder.body(Body::empty()).unwrap()
}

fn add_rdma_reply(resp: &mut Response, bytes: usize) {
    for (k, v) in rdma_sim::rdma_reply_headers(bytes) {
        if let Ok(name) = axum::http::HeaderName::from_bytes(k.as_bytes()) {
            if let Ok(val) = axum::http::HeaderValue::from_str(&v) {
                resp.headers_mut().insert(name, val);
            }
        }
    }
}

fn rdma_refuse(status: u16, key: &str) -> Response {
    let code = if status == 404 {
        "NoSuchKey"
    } else {
        "AccessDenied"
    };
    let mut resp = s3_error(status, code, Some(key));
    if let Ok(v) = axum::http::HeaderValue::from_str(&status.to_string()) {
        resp.headers_mut().insert("x-amz-rdma-reply", v);
    }
    resp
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
    let account = match authorize(&st, "GET", &uri, &headers, &[]) {
        Ok(a) => a,
        Err(r) => return (r, 0),
    };
    let Some((bucket, key)) = extract_bucket_key(uri.path()) else {
        return (s3_error(400, "InvalidRequest", None), 0);
    };
    if let Err((status, code)) = validate_object_name(&key) {
        return (s3_error(status, &code, Some(&key)), 0);
    }
    if !can(&st, account, "s3:GetObject", &arn_object(&bucket, &key)) {
        return (denied(), 0);
    }
    if let Some(r) = bucket_missing(&st, &bucket) {
        return (r, 0);
    }
    let permit = match acquire_read_permit(&st).await {
        Ok(p) => p,
        Err(r) => return (r, 0),
    };
    if st.store.faults.is_unreadable(&key) {
        return (s3_error(503, "SlowDown", Some(&key)), 0);
    }
    let action = st.store.faults.match_rule("GET", &key);
    apply_action_delay(&st, &action).await;
    if let Some(r) = action_status_response(&action, Some(&key)) {
        return (r, 0);
    }
    let Some(obj) = st.store.get_ref(&bucket, &key) else {
        return (missing_key(&st, account, &bucket, &key), 0);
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
    let mut body_start = 0usize;
    let mut send_len = full_len;
    let mut content_range: Option<String> = None;
    if let Some(rh) = headers.get("range").and_then(|v| v.to_str().ok()) {
        match parse_range_header(rh, full_len) {
            Ok(Some((rs, re))) => {
                status = 206;
                base_len = re - rs + 1;
                content_range = Some(format!("bytes {rs}-{re}/{full_len}"));
                body_start = rs;
                send_len = base_len;
            }
            Ok(None) => {}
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
    let mut owned_body: Option<Vec<u8>> = None;
    if let Some(a) = &action {
        if a.zero_body {
            send_len = 0;
            force_len = Some(0);
        }
        if let Some(n) = a.truncate_bytes {
            send_len = send_len.min(n);
        }
        if let Some(n) = a.drop_after_bytes {
            send_len = send_len.min(n);
        }
        if let Some(idx) = a.corrupt_at {
            if idx < send_len {
                let mut v = obj.body[body_start..body_start + send_len].to_vec();
                v[idx] ^= 0xFF;
                owned_body = Some(v);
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
    if send_len < base_len && !chunked {
        hdrs.insert("connection".into(), "close".into());
    }
    let payload_slice: &[u8] = match &owned_body {
        Some(v) => v.as_slice(),
        None => &obj.body[body_start..body_start + send_len],
    };
    if rdma_sim::has_nixl_headers(&headers) {
        let target = match rdma_sim::parse_request(&headers) {
            Ok(Some(t)) => t,
            Ok(None) => return (s3_error(400, "InvalidRequest", Some(&key)), 0),
            Err(e) => return (s3_error(400, "InvalidArgument", Some(&e.0)), 0),
        };
        if target.len != payload_slice.len() {
            return (s3_error(400, "InvalidArgument", Some(&key)), 0);
        }
        let plan = st
            .rdma_sim
            .select("GET", &key, action.as_ref().and_then(|a| a.rdma.as_deref()));
        match plan.behavior {
            Behavior::Ignore => {}
            Behavior::Refuse => return (rdma_refuse(plan.status, &key), 0),
            Behavior::Partial500 => {
                let half = payload_slice.len() / 2;
                if half > 0 {
                    let _ = rdma_sim::write_peer(&target, &payload_slice[..half]);
                }
                return (s3_error(500, "InternalError", Some(&key)), 0);
            }
            Behavior::Short => {
                let n = payload_slice.len().saturating_sub(1);
                if n > 0 {
                    let _ = rdma_sim::write_peer(&target, &payload_slice[..n]);
                }
                return (rdma_get_response(hdrs, n), base_len as u64);
            }
            Behavior::Deliver | Behavior::LateWrite => {
                if plan.behavior == Behavior::LateWrite && plan.delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(plan.delay_ms)).await;
                }
                match rdma_sim::write_peer(&target, payload_slice) {
                    Ok(_) => {
                        return (
                            rdma_get_response(hdrs, payload_slice.len()),
                            base_len as u64,
                        )
                    }
                    Err(e) => return (s3_error(500, "InternalError", Some(&e.0)), 0),
                }
            }
        }
    }
    let mut builder = Response::builder().status(status);
    for (k, v) in &hdrs {
        builder = builder.header(k, v);
    }
    let body = match owned_body {
        Some(v) => Bytes::from(v),
        None => Bytes::from_owner(BodyOwner {
            obj,
            start: body_start,
            len: send_len,
        }),
    };
    let resp = builder.body(body_with_bytes_permit(body, permit)).unwrap();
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
    let account = match authorize(&st, "HEAD", &uri, &headers, &[]) {
        Ok(a) => a,
        Err(r) => return (r, 0),
    };
    let Some((bucket, key)) = extract_bucket_key(uri.path()) else {
        return (s3_error(400, "InvalidRequest", None), 0);
    };
    if let Err((status, code)) = validate_object_name(&key) {
        return (s3_error(status, &code, Some(&key)), 0);
    }
    if !can(&st, account, "s3:GetObject", &arn_object(&bucket, &key)) {
        return (denied(), 0);
    }
    if let Some(r) = bucket_missing(&st, &bucket) {
        return (r, 0);
    }
    if st.store.faults.is_unreadable(&key) {
        return (s3_error(503, "SlowDown", Some(&key)), 0);
    }
    let action = st.store.faults.match_rule("HEAD", &key);
    apply_action_delay(&st, &action).await;
    if let Some(r) = action_status_response(&action, Some(&key)) {
        return (r, 0);
    }
    let Some(obj) = st.store.get_ref(&bucket, &key) else {
        return (missing_key(&st, account, &bucket, &key), 0);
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
    let account = match authorize(&st, "PUT", &uri, &headers, &data) {
        Ok(a) => a,
        Err(r) => return (r, n),
    };
    let Some((bucket, key)) = extract_bucket_key(uri.path()) else {
        return (s3_error(400, "InvalidRequest", None), n);
    };
    if let Err((status, code)) = validate_object_name(&key) {
        return (s3_error(status, &code, Some(&key)), n);
    }
    if !can(&st, account, "s3:PutObject", &arn_object(&bucket, &key)) {
        return (denied(), n);
    }
    if let Some(r) = bucket_missing(&st, &bucket) {
        return (r, n);
    }
    let action = st.store.faults.match_rule("PUT", &key);
    apply_action_delay(&st, &action).await;
    let apply_then_error = action.as_ref().map(|a| a.apply_then_error).unwrap_or(false);
    if !apply_then_error {
        if let Some(r) = action_status_response(&action, Some(&key)) {
            return (r, n);
        }
    }
    let query = uri.query().unwrap_or("");
    if let (Some(uid), Some(pn)) = (
        query_param(query, "uploadId"),
        query_param(query, "partNumber"),
    ) {
        if rdma_sim::has_nixl_headers(&headers) {
            let target = match rdma_sim::parse_request(&headers) {
                Ok(Some(t)) => t,
                Ok(None) => return (s3_error(400, "InvalidRequest", Some(&key)), n),
                Err(e) => return (s3_error(400, "InvalidArgument", Some(&e.0)), n),
            };
            let plan =
                st.rdma_sim
                    .select("PUT", &key, action.as_ref().and_then(|a| a.rdma.as_deref()));
            match plan.behavior {
                Behavior::Ignore => {
                    return multipart_upload_part(&st, &bucket, &key, &uid, &pn, data)
                }
                Behavior::Refuse => return (rdma_refuse(plan.status, &key), 0),
                Behavior::Partial500 => {
                    let _ = rdma_sim::read_peer(&target);
                    return (s3_error(500, "InternalError", Some(&key)), 0);
                }
                Behavior::Deliver | Behavior::LateWrite | Behavior::Short => {
                    if plan.behavior == Behavior::LateWrite && plan.delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(plan.delay_ms)).await;
                    }
                    let peer = match rdma_sim::read_peer(&target) {
                        Ok(b) => b,
                        Err(e) => return (s3_error(500, "InternalError", Some(&e.0)), 0),
                    };
                    let (stored, transferred) = if plan.behavior == Behavior::Short {
                        let keep = peer.len().saturating_sub(1);
                        (peer[..keep].to_vec(), keep)
                    } else {
                        (peer, target.len)
                    };
                    let (mut resp, _) =
                        multipart_upload_part(&st, &bucket, &key, &uid, &pn, stored);
                    if resp.status() == 200 {
                        add_rdma_reply(&mut resp, transferred);
                    }
                    return (resp, transferred as u64);
                }
            }
        }
        return multipart_upload_part(&st, &bucket, &key, &uid, &pn, data);
    }
    if query_param(query, "uploadId").is_some() {
        return (s3_error(400, "InvalidRequest", Some(&key)), n);
    }
    let ignore_conditions = action
        .as_ref()
        .map(|a| a.ignore_conditions)
        .unwrap_or(false);
    let (if_match, if_none_star) = if ignore_conditions {
        (None, false)
    } else {
        match parse_conditions(&headers) {
            Ok(v) => v,
            Err(r) => return (r, n),
        }
    };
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
    let obj = match st.store.put_cond(
        &bucket,
        &key,
        stored_body,
        meta,
        if_match.as_deref(),
        if_none_star,
    ) {
        Ok(o) => o,
        Err(fail) => return (cond_fail_response(fail, &key), n),
    };
    let unreadable = action.as_ref().and_then(|a| a.unreadable_after_put_ms);
    st.store.faults.note_put(&key, unreadable);
    if apply_then_error {
        if let Some(r) = action_status_response(&action, Some(&key)) {
            return (r, n);
        }
    }
    let resp = Response::builder()
        .status(200)
        .header("etag", format!("\"{}\"", obj.etag))
        .header("content-length", "0")
        .body(Body::empty())
        .unwrap();
    (resp, n)
}

fn multipart_upload_part(
    st: &Shared,
    bucket: &str,
    key: &str,
    upload_id: &str,
    part_number: &str,
    data: Vec<u8>,
) -> HandlerResult {
    let pn: u32 = match part_number.parse() {
        Ok(p) if (1..=10_000).contains(&p) => p,
        _ => {
            return (
                s3_error(400, "InvalidArgument", Some(key)),
                data.len() as u64,
            )
        }
    };
    let n = data.len() as u64;
    let etag = md5_hex(&data);
    {
        let mut uploads = st.store.uploads.lock().unwrap();
        let Some(u) = uploads.get_mut(upload_id) else {
            return (s3_error(404, "NoSuchUpload", Some(key)), n);
        };
        if u.bucket != bucket || u.key != key {
            return (s3_error(404, "NoSuchUpload", Some(key)), n);
        }
        u.parts.insert(pn, data);
    }
    let resp = Response::builder()
        .status(200)
        .header("etag", format!("\"{etag}\""))
        .header("content-length", "0")
        .body(Body::empty())
        .unwrap();
    (resp, n)
}

#[derive(Debug, Deserialize, Default)]
struct CompleteMultipartXml {
    #[serde(rename = "Part", default)]
    parts: Vec<CompletePartXml>,
}

#[derive(Debug, Deserialize, Default)]
struct CompletePartXml {
    #[serde(rename = "PartNumber", default)]
    part_number: u32,
    #[serde(rename = "ETag", default)]
    etag: String,
}

async fn multipart_post(
    State(st): State<Shared>,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let g = st.store.stats.begin("POST");
    let resp = multipart_post_inner(st.clone(), uri, headers, body).await;
    let err = resp.status().is_client_error() || resp.status().is_server_error();
    let mut g = g;
    g.error = err;
    g.finish();
    resp
}

async fn multipart_post_inner(st: Shared, uri: Uri, headers: HeaderMap, body: Body) -> Response {
    let data = match to_bytes(body, 64 * 1024 * 1024).await {
        Ok(b) => b.to_vec(),
        Err(e) => return s3_error(400, "InvalidRequest", Some(&e.to_string())),
    };
    let account = match authorize(&st, "POST", &uri, &headers, &data) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let Some((bucket, key)) = extract_bucket_key(uri.path()) else {
        return s3_error(400, "InvalidRequest", None);
    };
    if let Err((status, code)) = validate_object_name(&key) {
        return s3_error(status, &code, Some(&key));
    }
    let query = uri.query().unwrap_or("");
    let has_uploads = query
        .split('&')
        .any(|p| sigv4::percent_decode(p.split('=').next().unwrap_or("")) == "uploads");
    let upload_id = query_param(query, "uploadId");
    if !has_uploads && upload_id.is_none() {
        return s3_error(400, "InvalidRequest", Some(&key));
    }
    if !can(&st, account, "s3:PutObject", &arn_object(&bucket, &key)) {
        return denied();
    }
    if let Some(r) = bucket_missing(&st, &bucket) {
        return r;
    }
    let action = st.store.faults.match_rule("POST", &key);
    apply_action_delay(&st, &action).await;
    if let Some(r) = action_status_response(&action, Some(&key)) {
        return r;
    }
    if has_uploads {
        let mut meta = BTreeMap::new();
        for (name, value) in headers.iter() {
            if let Some(k) = strip_meta_prefix(name.as_str()) {
                meta.insert(k, value.to_str().unwrap_or("").to_string());
            }
        }
        let id = st.store.new_upload_id();
        st.store.uploads.lock().unwrap().insert(
            id.clone(),
            Upload {
                bucket: bucket.clone(),
                key: key.clone(),
                meta,
                parts: BTreeMap::new(),
            },
        );
        let xml = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><InitiateMultipartUploadResult><Bucket>{}</Bucket><Key>{}</Key><UploadId>{}</UploadId></InitiateMultipartUploadResult>",
            crate::rustfs_rules::xml_escape(&bucket),
            crate::rustfs_rules::xml_escape(&key),
            id
        );
        return xml_response(200, xml);
    }
    let Some(upload_id) = upload_id else {
        return s3_error(400, "InvalidRequest", Some(&key));
    };
    let upload = {
        let uploads = st.store.uploads.lock().unwrap();
        match uploads.get(&upload_id) {
            Some(u) if u.bucket == bucket && u.key == key => Some(u.clone()),
            _ => None,
        }
    };
    let Some(upload) = upload else {
        return s3_error(404, "NoSuchUpload", Some(&key));
    };
    let text = String::from_utf8_lossy(&data);
    let parsed: CompleteMultipartXml = match quick_xml::de::from_str(&text) {
        Ok(v) => v,
        Err(_) => return s3_error(400, "MalformedXML", Some(&key)),
    };
    if parsed.parts.is_empty() {
        return s3_error(400, "MalformedXML", Some(&key));
    }
    let mut listed: Vec<(u32, String)> = parsed
        .parts
        .into_iter()
        .map(|p| (p.part_number, p.etag.trim().trim_matches('"').to_string()))
        .collect();
    listed.sort_by_key(|(n, _)| *n);
    for (idx, (num, etag)) in listed.iter().enumerate() {
        if *num != (idx as u32 + 1) {
            return s3_error(400, "InvalidPart", Some(&key));
        }
        let Some(part) = upload.parts.get(num) else {
            return s3_error(400, "InvalidPart", Some(&key));
        };
        if !etag.is_empty() && !etag.eq_ignore_ascii_case(&md5_hex(part)) {
            return s3_error(400, "InvalidPart", Some(&key));
        }
    }
    let mut combined = Vec::new();
    for (num, _) in &listed {
        if let Some(p) = upload.parts.get(num) {
            combined.extend_from_slice(p);
        }
    }
    let (if_match, if_none_star) = match parse_conditions(&headers) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let obj = match st.store.put_cond(
        &bucket,
        &key,
        combined,
        upload.meta.clone(),
        if_match.as_deref(),
        if_none_star,
    ) {
        Ok(o) => o,
        Err(fail) => return cond_fail_response(fail, &key),
    };
    st.store.uploads.lock().unwrap().remove(&upload_id);
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><CompleteMultipartUploadResult><Location>{}/{}</Location><Bucket>{}</Bucket><Key>{}</Key><ETag>&quot;{}&quot;</ETag></CompleteMultipartUploadResult>",
        crate::rustfs_rules::xml_escape(&bucket),
        crate::rustfs_rules::xml_escape(&key),
        crate::rustfs_rules::xml_escape(&bucket),
        crate::rustfs_rules::xml_escape(&key),
        obj.etag
    );
    xml_response(200, xml)
}

async fn delete_object_or_abort(
    State(st): State<Shared>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let g = st.store.stats.begin("DELETE");
    let resp = delete_object_or_abort_inner(st.clone(), uri, headers).await;
    let err = resp.status().is_client_error() || resp.status().is_server_error();
    let mut g = g;
    g.error = err;
    g.finish();
    resp
}

async fn delete_object_or_abort_inner(st: Shared, uri: Uri, headers: HeaderMap) -> Response {
    let account = match authorize(&st, "DELETE", &uri, &headers, &[]) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let Some((bucket, key)) = extract_bucket_key(uri.path()) else {
        return s3_error(400, "InvalidRequest", None);
    };
    if let Err((status, code)) = validate_object_name(&key) {
        return s3_error(status, &code, Some(&key));
    }
    if let Some(r) = bucket_missing(&st, &bucket) {
        return r;
    }
    let action = st.store.faults.match_rule("DELETE", &key);
    apply_action_delay(&st, &action).await;
    if let Some(r) = action_status_response(&action, Some(&key)) {
        return r;
    }
    let query = uri.query().unwrap_or("");
    if let Some(upload_id) = query_param(query, "uploadId") {
        if !can(
            &st,
            account,
            "s3:AbortMultipartUpload",
            &arn_object(&bucket, &key),
        ) {
            return denied();
        }
        let existed = st
            .store
            .uploads
            .lock()
            .unwrap()
            .remove(&upload_id)
            .is_some();
        if existed {
            return Response::builder().status(204).body(Body::empty()).unwrap();
        }
        return s3_error(404, "NoSuchUpload", Some(&key));
    }
    if !can(&st, account, "s3:DeleteObject", &arn_object(&bucket, &key)) {
        return denied();
    }
    let (if_match, _) = match parse_conditions(&headers) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match st.store.delete_one(&bucket, &key, if_match.as_deref()) {
        Ok(_) => Response::builder().status(204).body(Body::empty()).unwrap(),
        Err(fail) => cond_fail_response(fail, &key),
    }
}

#[derive(Debug, Deserialize, Default)]
struct DeleteXml {
    #[serde(rename = "Object", default)]
    objects: Vec<DeleteObjectXml>,
    #[serde(rename = "Quiet", default)]
    quiet: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
struct DeleteObjectXml {
    #[serde(rename = "Key", default)]
    key: String,
    #[serde(rename = "ETag", default)]
    etag: Option<String>,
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
    let account = match authorize(&st, "POST", &uri, &headers, &data) {
        Ok(a) => a,
        Err(r) => return (r, 0),
    };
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
    // EN-12 action map: DeleteObjects authorizes per-key s3:DeleteObject only;
    // no bucket-level s3:ListBucket gate ahead of per-key checks.
    if let Some(r) = bucket_missing(&st, &bucket) {
        return (r, 0);
    }
    let text = String::from_utf8_lossy(&data);
    let parsed: DeleteXml = match quick_xml::de::from_str(&text) {
        Ok(v) => v,
        Err(_) => return (s3_error(400, "MalformedXML", None), 0),
    };
    if parsed.objects.len() > 1000 {
        return (s3_error(400, "MalformedXML", None), 0);
    }
    let quiet = parsed.quiet.unwrap_or(false);
    let mut deleted = Vec::new();
    let mut errors: Vec<DeleteError> = Vec::new();
    let mut candidates: Vec<(String, Option<String>)> = Vec::new();
    for obj in &parsed.objects {
        let key = obj.key.clone();
        if let Err((status, code)) = validate_object_name(&key) {
            let _ = status;
            errors.push(DeleteError {
                key,
                code,
                message: "The object name is invalid.".to_string(),
            });
            continue;
        }
        if !can(&st, account, "s3:DeleteObject", &arn_object(&bucket, &key)) {
            errors.push(DeleteError {
                key,
                code: "AccessDenied".to_string(),
                message: "Access Denied".to_string(),
            });
            continue;
        }
        let action = st.store.faults.match_rule("DELETE", &key);
        apply_action_delay(&st, &action).await;
        if let Some(status) = action.as_ref().and_then(|a| a.status) {
            if status != 200 {
                let code = action
                    .as_ref()
                    .and_then(|a| a.code.clone())
                    .unwrap_or_else(|| error_code_for_status(status).to_string());
                errors.push(DeleteError {
                    message: error_message(&code, &key),
                    key,
                    code,
                });
                continue;
            }
        }
        let etag = obj
            .etag
            .as_deref()
            .map(|e| e.trim().trim_matches('"').to_string());
        candidates.push((key, etag));
    }
    let results = st.store.delete_batch(&bucket, &candidates);
    for ((key, _), res) in candidates.into_iter().zip(results) {
        match res {
            Ok(_) => deleted.push(key),
            Err(_) => errors.push(DeleteError {
                key,
                code: "PreconditionFailed".to_string(),
                message: "At least one of the pre-conditions you specified did not hold."
                    .to_string(),
            }),
        }
    }
    let body_out = delete_result_xml_entries(&deleted, &errors, quiet);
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
    let account = match authorize(&st, "GET", &uri, &headers, &[]) {
        Ok(a) => a,
        Err(r) => return (r, 0),
    };
    let Some(bucket) = extract_bucket(uri.path()).map(|s| s.to_string()) else {
        return (s3_error(400, "InvalidRequest", None), 0);
    };
    if !can(&st, account, "s3:ListBucket", &arn_bucket(&bucket)) {
        return (denied(), 0);
    }
    if let Some(r) = bucket_missing(&st, &bucket) {
        return (r, 0);
    }
    let query = uri.query().unwrap_or("").to_string();
    let prefix = query_param(&query, "prefix").unwrap_or_default();
    let max_keys_raw = query_param(&query, "max-keys");
    let requested: i64 = match max_keys_raw.as_deref() {
        None => 1000,
        Some(s) => match s.parse::<i64>() {
            Ok(v) if v >= 0 => v,
            _ => return (s3_error(400, "InvalidArgument", None), 0),
        },
    };
    let max_keys = (requested.min(1000)) as usize;
    let delimiter = query_param(&query, "delimiter").unwrap_or_default();
    let token = query_param(&query, "continuation-token");
    let start_after = match token {
        Some(t) => Some(t),
        None => query_param(&query, "start-after"),
    };
    let action = st.store.faults.match_rule("LIST", &prefix);
    apply_action_delay(&st, &action).await;
    if let Some(r) = action_status_response(&action, None) {
        return (r, 0);
    }
    let page = st.store.list_meta(
        &bucket,
        &prefix,
        start_after.as_deref(),
        &delimiter,
        max_keys,
    );
    let rows: Vec<(String, u64, String, u64)> = page
        .entries
        .iter()
        .map(|e| (e.key.clone(), e.size, e.etag.clone(), e.last_modified_ms))
        .collect();
    let body = crate::rustfs_rules::list_xml_full(
        &bucket,
        &rows,
        &page.common_prefixes,
        page.next.as_deref(),
        &prefix,
        max_keys,
    );
    let n = body.len() as u64;
    (xml_response(200, body), n)
}

async fn head_bucket(State(st): State<Shared>, uri: Uri, headers: HeaderMap) -> Response {
    let account = match authorize(&st, "HEAD", &uri, &headers, &[]) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let Some(bucket) = extract_bucket(uri.path()).map(|s| s.to_string()) else {
        return s3_error(400, "InvalidRequest", None);
    };
    if !can(&st, account, "s3:ListBucket", &arn_bucket(&bucket)) {
        return denied();
    }
    if let Some(r) = bucket_missing(&st, &bucket) {
        return r;
    }
    Response::builder()
        .status(200)
        .header("content-length", "0")
        .body(Body::empty())
        .unwrap()
}

async fn create_bucket(State(st): State<Shared>, uri: Uri, headers: HeaderMap) -> Response {
    let account = match authorize(&st, "PUT", &uri, &headers, &[]) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let Some(bucket) = extract_bucket(uri.path()).map(|s| s.to_string()) else {
        return s3_error(400, "InvalidRequest", None);
    };
    if !can(&st, account, "s3:CreateBucket", &arn_bucket(&bucket)) {
        return denied();
    }
    st.store.create_bucket(&bucket);
    Response::builder()
        .status(200)
        .header("content-length", "0")
        .body(Body::empty())
        .unwrap()
}

async fn delete_bucket(State(st): State<Shared>, uri: Uri, headers: HeaderMap) -> Response {
    let account = match authorize(&st, "DELETE", &uri, &headers, &[]) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let Some(bucket) = extract_bucket(uri.path()).map(|s| s.to_string()) else {
        return s3_error(400, "InvalidRequest", None);
    };
    if !can(&st, account, "s3:DeleteBucket", &arn_bucket(&bucket)) {
        return denied();
    }
    if let Some(r) = bucket_missing(&st, &bucket) {
        return r;
    }
    if !st.store.all_keys(&bucket).is_empty() {
        return s3_error(409, "BucketNotEmpty", None);
    }
    st.store.remove_bucket(&bucket);
    Response::builder().status(204).body(Body::empty()).unwrap()
}

async fn list_buckets(State(st): State<Shared>) -> Json<Value> {
    Json(json!({"buckets": st.store.buckets()}))
}

#[derive(Debug, Deserialize)]
struct BucketReq {
    bucket: String,
}

async fn create_bucket_admin(State(st): State<Shared>, Json(req): Json<BucketReq>) -> Json<Value> {
    st.store.create_bucket(&req.bucket);
    Json(json!({"ok": true, "bucket": req.bucket}))
}

// ---------- admin plane ----------

async fn healthz() -> Json<Value> {
    Json(json!({"status": "ok"}))
}

async fn reset(State(st): State<Shared>) -> Json<Value> {
    st.store.reset();
    st.rdma_sim.clear();
    Json(json!({"ok": true}))
}

async fn get_rdma_sim(State(st): State<Shared>) -> Json<Value> {
    Json(st.rdma_sim.doc_json())
}

async fn set_rdma_sim(State(st): State<Shared>, Json(doc): Json<RdmaSimDoc>) -> Json<Value> {
    let n = doc.rules.len();
    st.rdma_sim.set_doc(doc);
    Json(json!({"ok": true, "count": n}))
}

async fn clear_rdma_sim(State(st): State<Shared>) -> Json<Value> {
    st.rdma_sim.clear();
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
        let (s, rh, b) = call(&app, "PUT", "/b//bad//key", HeaderMap::new(), b"x".to_vec()).await;
        assert_eq!(s, 400);
        let body = String::from_utf8_lossy(&b);
        assert!(body.contains("<Code>InvalidObjectName</Code>"));
        let rid = rh.get("x-amz-request-id").unwrap().to_str().unwrap();
        assert!(
            body.contains(&format!("<RequestId>{rid}</RequestId>")),
            "{body}"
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
        let (s, rh, b) = call(
            &app,
            "GET",
            "/bucket/kv/ns/a/b/k.kv",
            HeaderMap::new(),
            vec![],
        )
        .await;
        assert_eq!(s, 404);
        let body = String::from_utf8_lossy(&b);
        assert!(body.contains("<Code>NoSuchKey</Code>"));
        let rid = rh.get("x-amz-request-id").unwrap().to_str().unwrap();
        assert!(
            body.contains(&format!("<RequestId>{rid}</RequestId>")),
            "{body}"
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
        // Satisfiable-syntax but unsatisfiable ranges -> 416 with Content-Range */total.
        let (s, rh, _b) = call(
            &app,
            "GET",
            "/bucket/kv/ns/a/b/ab-g0.kv",
            range_headers("bytes=20-30"),
            vec![],
        )
        .await;
        assert_eq!(s, 416);
        assert_eq!(rh.get("content-range").unwrap(), "bytes */10");
        // RustFS 1.1.0 ignores malformed, reversed, suffix-0, and multi-range headers.
        for ignored in ["bytes=5-2", "bytes=abc", "bytes=0-1,3-4", "bytes=-0"] {
            let (s, rh, b) = call(
                &app,
                "GET",
                "/bucket/kv/ns/a/b/ab-g0.kv",
                range_headers(ignored),
                vec![],
            )
            .await;
            assert_eq!(s, 200, "range {ignored}");
            assert_eq!(b, b"0123456789");
            assert!(rh.get("content-range").is_none());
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
    #[tokio::test]
    async fn conditional_write_semantics() {
        let (app, _) = build_app(true, None);
        let put = |body: &'static [u8]| body.to_vec();
        let (s, rh, _) = call(&app, "PUT", "/b/kv/c", HeaderMap::new(), put(b"one")).await;
        assert_eq!(s, 200);
        let etag = rh.get("etag").unwrap().to_str().unwrap().to_string();
        // If-None-Match: * on existing -> 412.
        let mut h = HeaderMap::new();
        h.insert("if-none-match", "*".parse().unwrap());
        let (s, _, b) = call(&app, "PUT", "/b/kv/c", h, put(b"two")).await;
        assert_eq!(s, 412);
        assert!(String::from_utf8_lossy(&b).contains("PreconditionFailed"));
        // If-None-Match with an ETag -> 501.
        let mut h = HeaderMap::new();
        h.insert("if-none-match", format!("\"{etag}\"").parse().unwrap());
        assert_eq!(call(&app, "PUT", "/b/kv/c", h, put(b"two")).await.0, 501);
        // If-Match wrong -> 412; right -> 200.
        let mut h = HeaderMap::new();
        h.insert("if-match", "\"deadbeef\"".parse().unwrap());
        assert_eq!(call(&app, "PUT", "/b/kv/c", h, put(b"two")).await.0, 412);
        let mut h = HeaderMap::new();
        h.insert("if-match", etag.parse().unwrap());
        let (s, rh, _) = call(&app, "PUT", "/b/kv/c", h, put(b"two")).await;
        assert_eq!(s, 200);
        let etag2 = rh.get("etag").unwrap().to_str().unwrap().to_string();
        assert_ne!(etag, etag2);
        // Missing object: If-Match (including *) -> 404 NoSuchKey.
        for star in ["*", "\"abc\""] {
            let mut h = HeaderMap::new();
            h.insert("if-match", star.parse().unwrap());
            let (s, _, b) = call(&app, "PUT", "/b/kv/missing", h, put(b"x")).await;
            assert_eq!(s, 404, "if-match {star}");
            assert!(String::from_utf8_lossy(&b).contains("NoSuchKey"));
        }
        // If-None-Match: * on missing succeeds.
        let mut h = HeaderMap::new();
        h.insert("if-none-match", "*".parse().unwrap());
        assert_eq!(call(&app, "PUT", "/b/kv/new", h, put(b"x")).await.0, 200);
        // Both headers: If-Match checked first.
        let mut h = HeaderMap::new();
        h.insert("if-match", "\"deadbeef\"".parse().unwrap());
        h.insert("if-none-match", "*".parse().unwrap());
        assert_eq!(call(&app, "PUT", "/b/kv/c", h, put(b"three")).await.0, 412);
        // Fault ignore_conditions bypasses the precondition and overwrites.
        let rules = r#"{"rules":[{"id":"ic","op":"PUT","key":"kv/c","ignore_conditions":true}]}"#;
        admin(&app, "POST", "/_mock/faults", Some(rules)).await;
        let mut h = HeaderMap::new();
        h.insert("if-match", "\"deadbeef\"".parse().unwrap());
        assert_eq!(
            call(&app, "PUT", "/b/kv/c", h, put(b"ignored")).await.0,
            200
        );
        // apply_then_error writes the object but returns the configured error.
        let rules = r#"{"rules":[{"id":"ate","op":"PUT","key":"kv/ate","status":500,"apply_then_error":true}]}"#;
        admin(&app, "POST", "/_mock/faults", Some(rules)).await;
        assert_eq!(
            call(&app, "PUT", "/b/kv/ate", HeaderMap::new(), put(b"done"))
                .await
                .0,
            500
        );
        admin(&app, "DELETE", "/_mock/faults", None).await;
        let (s, _, b) = call(&app, "GET", "/b/kv/ate", HeaderMap::new(), vec![]).await;
        assert_eq!(s, 200);
        assert_eq!(b, b"done");
    }

    #[tokio::test]
    async fn multipart_lifecycle() {
        let (app, _) = build_app(true, None);
        let mut eh = HeaderMap::new();
        eh.insert("x-amz-meta-kv-ns", "ns1".parse().unwrap());
        let (s, _, b) = call(&app, "POST", "/b/kv/mp?uploads", eh, vec![]).await;
        assert_eq!(s, 200);
        let xml = String::from_utf8_lossy(&b).to_string();
        let upload_id = xml
            .split("<UploadId>")
            .nth(1)
            .and_then(|r| r.split("</UploadId>").next())
            .unwrap()
            .to_string();
        // Upload part 2 first, then part 1 (out of order).
        let (s, rh, _) = call(
            &app,
            "PUT",
            &format!("/b/kv/mp?partNumber=2&uploadId={upload_id}"),
            HeaderMap::new(),
            b"world".to_vec(),
        )
        .await;
        assert_eq!(s, 200);
        let etag2 = rh.get("etag").unwrap().to_str().unwrap().to_string();
        let (s, rh, _) = call(
            &app,
            "PUT",
            &format!("/b/kv/mp?partNumber=1&uploadId={upload_id}"),
            HeaderMap::new(),
            b"hello ".to_vec(),
        )
        .await;
        assert_eq!(s, 200);
        let etag1 = rh.get("etag").unwrap().to_str().unwrap().to_string();
        // Complete lists parts out of order.
        let body = format!(
            "<CompleteMultipartUpload><Part><PartNumber>2</PartNumber><ETag>{etag2}</ETag></Part><Part><PartNumber>1</PartNumber><ETag>{etag1}</ETag></Part></CompleteMultipartUpload>"
        );
        let (s, _, b) = call(
            &app,
            "POST",
            &format!("/b/kv/mp?uploadId={upload_id}"),
            HeaderMap::new(),
            body.as_bytes().to_vec(),
        )
        .await;
        assert_eq!(s, 200, "{}", String::from_utf8_lossy(&b));
        let (s, rh, b) = call(&app, "GET", "/b/kv/mp", HeaderMap::new(), vec![]).await;
        assert_eq!(s, 200);
        assert_eq!(b, b"hello world");
        assert_eq!(rh.get("x-amz-meta-kv-ns").unwrap(), "ns1");
        // Reusing the completed upload id fails with NoSuchUpload.
        let (s, _, b) = call(
            &app,
            "POST",
            &format!("/b/kv/mp?uploadId={upload_id}"),
            HeaderMap::new(),
            body.as_bytes().to_vec(),
        )
        .await;
        assert_eq!(s, 404);
        assert!(String::from_utf8_lossy(&b).contains("NoSuchUpload"));
        // Missing part is rejected; abort removes the upload.
        let (s, _, b) = call(&app, "POST", "/b/kv/mp2?uploads", HeaderMap::new(), vec![]).await;
        assert_eq!(s, 200);
        let xml = String::from_utf8_lossy(&b).to_string();
        let id2 = xml
            .split("<UploadId>")
            .nth(1)
            .and_then(|r| r.split("</UploadId>").next())
            .unwrap()
            .to_string();
        let bad = "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber></Part></CompleteMultipartUpload>";
        let (s, _, b) = call(
            &app,
            "POST",
            &format!("/b/kv/mp2?uploadId={id2}"),
            HeaderMap::new(),
            bad.as_bytes().to_vec(),
        )
        .await;
        assert_eq!(s, 400);
        assert!(String::from_utf8_lossy(&b).contains("InvalidPart"));
        assert_eq!(
            call(
                &app,
                "DELETE",
                &format!("/b/kv/mp2?uploadId={id2}"),
                HeaderMap::new(),
                vec![]
            )
            .await
            .0,
            204
        );
        assert_eq!(
            call(
                &app,
                "PUT",
                &format!("/b/kv/mp2?partNumber=1&uploadId={id2}"),
                HeaderMap::new(),
                b"x".to_vec()
            )
            .await
            .0,
            404
        );
        // Complete honours If-Match: missing object -> 404.
        let (s, _, b) = call(&app, "POST", "/b/kv/mp3?uploads", HeaderMap::new(), vec![]).await;
        assert_eq!(s, 200);
        let xml = String::from_utf8_lossy(&b).to_string();
        let id3 = xml
            .split("<UploadId>")
            .nth(1)
            .and_then(|r| r.split("</UploadId>").next())
            .unwrap()
            .to_string();
        let (_, rh, _) = call(
            &app,
            "PUT",
            &format!("/b/kv/mp3?partNumber=1&uploadId={id3}"),
            HeaderMap::new(),
            b"x".to_vec(),
        )
        .await;
        let et = rh.get("etag").unwrap().to_str().unwrap().to_string();
        let ok_body = format!(
            "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>{et}</ETag></Part></CompleteMultipartUpload>"
        );
        let mut h = HeaderMap::new();
        h.insert("if-match", "*".parse().unwrap());
        let (s, _, _) = call(
            &app,
            "POST",
            &format!("/b/kv/mp3?uploadId={id3}"),
            h,
            ok_body.as_bytes().to_vec(),
        )
        .await;
        assert_eq!(s, 404);
    }

    #[tokio::test]
    async fn iam_enforcement_delete_and_strict_buckets() {
        use crate::iam::{Account, Auth, Policy};
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/iam");
        let inst =
            Policy::parse(&std::fs::read_to_string(root.join("instance-policy.json")).unwrap())
                .unwrap();
        let kvcat =
            Policy::parse(&std::fs::read_to_string(root.join("kvcat-policy.json")).unwrap())
                .unwrap();
        let auth = Auth {
            accounts: vec![Account {
                access_key: TEST_ACCESS_KEY.into(),
                secret_key: TEST_SECRET_KEY.into(),
                policy: inst,
            }],
            enforce: true,
        };
        let faults = Arc::new(FaultEngine::new());
        let store = Arc::new(MockStore::with_strict(None, faults, true));
        store.create_bucket("kv-tier1");
        let state = Arc::new(AppState::with_auth(
            store.clone(),
            false,
            auth,
            "us-east-1".into(),
        ));
        let app = router(state);
        // Instance can PUT/GET rows.
        let h = signed_headers("PUT", "/kv-tier1/kv/r", b"1", BTreeMap::new());
        assert_eq!(
            call(&app, "PUT", "/kv-tier1/kv/r", h, b"1".to_vec())
                .await
                .0,
            200
        );
        let h = signed_headers("GET", "/kv-tier1/kv/missing", b"", BTreeMap::new());
        assert_eq!(
            call(&app, "GET", "/kv-tier1/kv/missing", h, vec![]).await.0,
            404
        );
        // Instance can read snap-latest but is denied other meta objects.
        let h = signed_headers(
            "GET",
            "/kvcat-meta/kvcat-meta/kv-tier1/state-latest.zst",
            b"",
            BTreeMap::new(),
        );
        let (s, _, b) = call(
            &app,
            "GET",
            "/kvcat-meta/kvcat-meta/kv-tier1/state-latest.zst",
            h,
            vec![],
        )
        .await;
        assert_eq!(s, 403);
        assert!(String::from_utf8_lossy(&b).contains("AccessDenied"));
        // Unknown credential -> 403.
        let h = signed_headers("GET", "/kv-tier1/kv/r", b"", BTreeMap::new());
        let mut h2 = h.clone();
        h2.insert("authorization", "AWS4-HMAC-SHA256 Credential=nobody/20260101/us-east-1/s3/aws4_request, SignedHeaders=host, Signature=00".parse().unwrap());
        assert_eq!(call(&app, "GET", "/kv-tier1/kv/r", h2, vec![]).await.0, 403);
        // Missing bucket -> 404 NoSuchBucket.
        let h = signed_headers("GET", "/kv-nope/kv/x", b"", BTreeMap::new());
        let (s, _, b) = call(&app, "GET", "/kv-nope/kv/x", h, vec![]).await;
        assert_eq!(s, 404);
        assert!(String::from_utf8_lossy(&b).contains("NoSuchBucket"));
        // Instance cannot delete; DeleteObjects reports per-key AccessDenied.
        let body = b"<Delete><Object><Key>kv/r</Key></Object></Delete>".to_vec();
        let mut h = signed_headers("POST", "/kv-tier1?delete=", &[], BTreeMap::new());
        h.insert("content-md5", "abc".parse().unwrap());
        let (s, _, b) = call(&app, "POST", "/kv-tier1?delete=", h, body).await;
        assert_eq!(s, 200);
        let xml = String::from_utf8_lossy(&b).to_string();
        assert!(xml.contains("<Error><Key>kv/r</Key><Code>AccessDenied</Code>"));
        assert!(!xml.contains("<Deleted>"));
        // kvcat account can delete rows and nonexistent keys are echoed as Deleted.
        let mut kvcat_auth = Auth::default();
        kvcat_auth.accounts.push(Account {
            access_key: "kvcatkey".into(),
            secret_key: "kvcatsk".into(),
            policy: kvcat,
        });
        kvcat_auth.enforce = true;
        let store2 = Arc::new(MockStore::with_strict(
            None,
            Arc::new(FaultEngine::new()),
            true,
        ));
        store2.create_bucket("kv-tier1");
        store2.put("kv-tier1", "kv/r", b"1".to_vec(), BTreeMap::new());
        store2.put("kv-tier1", "kv/other", b"2".to_vec(), BTreeMap::new());
        let state2 = Arc::new(AppState::with_auth(
            store2.clone(),
            false,
            kvcat_auth,
            "us-east-1".into(),
        ));
        let app2 = router(state2);
        let creds2 = Credentials {
            access_key_id: "kvcatkey".into(),
            secret_access_key: "kvcatsk".into(),
            session_token: None,
        };
        let sign2 = |method: &str, path_with_query: &str, body: &[u8]| -> HeaderMap {
            let (path, query) = match path_with_query.split_once('?') {
                Some((p, q)) => (p, q),
                None => (path_with_query, ""),
            };
            let mut h = BTreeMap::new();
            h.insert("host".into(), "127.0.0.1:9100".into());
            h.insert("x-amz-content-sha256".into(), "UNSIGNED-PAYLOAD".into());
            let amz = amz_date_from_epoch(epoch_now());
            sign_request(
                method,
                path,
                query,
                &mut h,
                "UNSIGNED-PAYLOAD",
                &creds2,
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
        };
        let body =
            b"<Delete><Object><Key>kv/r</Key></Object><Object><Key>kv/gone</Key></Object></Delete>"
                .to_vec();
        let mut h = sign2("POST", "/kv-tier1?delete=", &body);
        h.insert("content-md5", "abc".parse().unwrap());
        let (s, _, b) = call(&app2, "POST", "/kv-tier1?delete=", h, body).await;
        assert_eq!(s, 200);
        let xml = String::from_utf8_lossy(&b).to_string();
        assert!(xml.contains("<Deleted><Key>kv/r</Key></Deleted>"));
        assert!(xml.contains("<Deleted><Key>kv/gone</Key></Deleted>"));
        // kvcat cannot PUT rows.
        let h = sign2("PUT", "/kv-tier1/kv/r", b"x");
        assert_eq!(
            call(&app2, "PUT", "/kv-tier1/kv/r", h, b"x".to_vec())
                .await
                .0,
            403
        );
        // Quiet responses omit Deleted but include errors.
        let body = b"<Delete><Quiet>true</Quiet><Object><Key>kv/other</Key></Object><Object><Key>kv/denied</Key></Object></Delete>".to_vec();
        let mut h = sign2("POST", "/kv-tier1?delete=", &body);
        h.insert("content-md5", "abc".parse().unwrap());
        let (s, _, b) = call(&app2, "POST", "/kv-tier1?delete=", h, body).await;
        assert_eq!(s, 200);
        assert!(!String::from_utf8_lossy(&b).contains("<Deleted>"));
    }

    #[tokio::test]
    async fn permissions_without_list_bucket_return_403_on_missing() {
        use crate::iam::{Account, Auth, Policy};
        let policy = Policy::parse(
            r#"{"Statement":[{"Effect":"Allow","Action":["s3:GetObject"],"Resource":["arn:aws:s3:::kv-tier1/kv/*"]}]}"#,
        )
        .unwrap();
        let mut auth = Auth::default();
        auth.accounts.push(Account {
            access_key: TEST_ACCESS_KEY.into(),
            secret_key: TEST_SECRET_KEY.into(),
            policy,
        });
        auth.enforce = true;
        let store = Arc::new(MockStore::with_strict(
            None,
            Arc::new(FaultEngine::new()),
            false,
        ));
        let state = Arc::new(AppState::with_auth(store, false, auth, "us-east-1".into()));
        let app = router(state);
        let h = signed_headers("GET", "/kv-tier1/kv/missing", b"", BTreeMap::new());
        let (s, _, b) = call(&app, "GET", "/kv-tier1/kv/missing", h, vec![]).await;
        assert_eq!(s, 403);
        assert!(String::from_utf8_lossy(&b).contains("AccessDenied"));
    }

    #[tokio::test]
    async fn list_start_after_max_keys_and_request_id() {
        let (app, _) = build_app(true, None);
        for k in ["a", "b", "c", "d"] {
            call(
                &app,
                "PUT",
                &format!("/b/p/{k}"),
                HeaderMap::new(),
                b"v".to_vec(),
            )
            .await;
        }
        let (s, rh, b) = call(
            &app,
            "GET",
            "/b?list-type=2&prefix=p%2F&start-after=p%2Fb&max-keys=2",
            HeaderMap::new(),
            vec![],
        )
        .await;
        assert_eq!(s, 200);
        assert!(rh.get("x-amz-request-id").is_some());
        let xml = String::from_utf8_lossy(&b).to_string();
        assert!(!xml.contains("<Key>p/b</Key>"));
        assert!(xml.contains("<Key>p/c</Key>") && xml.contains("<Key>p/d</Key>"));
        assert!(xml.contains("<MaxKeys>2</MaxKeys>"));
        let (s, _, b) = call(
            &app,
            "GET",
            "/b?list-type=2&max-keys=5000",
            HeaderMap::new(),
            vec![],
        )
        .await;
        assert_eq!(s, 200);
        assert!(String::from_utf8_lossy(&b).contains("<MaxKeys>1000</MaxKeys>"));
    }

    #[tokio::test]
    async fn overload_slowdown_after_primary_and_degraded_exhausted() {
        let faults = Arc::new(FaultEngine::new());
        let store = Arc::new(MockStore::new(None, faults));
        store.put("b", "kv/x", b"hello".to_vec(), BTreeMap::new());
        let state = Arc::new(
            AppState::new(
                store,
                true,
                Credentials {
                    access_key_id: TEST_ACCESS_KEY.into(),
                    secret_access_key: TEST_SECRET_KEY.into(),
                    session_token: None,
                },
                "us-east-1".into(),
            )
            .with_permits(1),
        );
        // Occupy both primary and degraded permits.
        let p1 = state
            .primary_permits
            .as_ref()
            .unwrap()
            .clone()
            .acquire_owned()
            .await
            .unwrap();
        let p2 = state
            .degraded_permits
            .as_ref()
            .unwrap()
            .clone()
            .acquire_owned()
            .await
            .unwrap();
        let app = router(state);
        let pending = call(&app, "GET", "/b/kv/x", HeaderMap::new(), vec![]);
        let (s, _, b) = tokio::time::timeout(std::time::Duration::from_secs(7), pending)
            .await
            .expect("request should finish after 5s wait");
        assert_eq!(s, 503);
        assert!(String::from_utf8_lossy(&b).contains("SlowDown"));
        drop(p1);
        drop(p2);
    }

    fn nixl_headers(slot_addr: usize, slot_len: usize) -> BTreeMap<String, String> {
        use base64::Engine as _;
        let md = json!({
            "stub": 1,
            "pid": std::process::id(),
            "name": "test",
            "regions": [[slot_addr, slot_len]],
        });
        let md_b64 = base64::engine::general_purpose::STANDARD.encode(md.to_string());
        BTreeMap::from([
            ("x-rustfs-nixl-agent".to_string(), "sim".to_string()),
            ("x-rustfs-nixl-metadata".to_string(), md_b64),
            (
                "x-rustfs-nixl-buffer".to_string(),
                format!("dram:0:0x{slot_addr:x}:{slot_len}"),
            ),
        ])
    }

    #[tokio::test]
    async fn rdma_sim_delivers_reads_and_writes_parts_via_peer_memory() {
        let (app, _store) = build_app(false, None);
        let payload: Vec<u8> = (0u8..32).collect();
        let mut slot = vec![0u8; payload.len()];
        let addr = slot.as_mut_ptr() as usize;
        let extra = nixl_headers(addr, payload.len());

        // Seed object via normal PUT.
        let (s, _, _) = call(
            &app,
            "PUT",
            "/b/kv/rdma",
            signed_headers("PUT", "/b/kv/rdma", &payload, BTreeMap::new()),
            payload.clone(),
        )
        .await;
        assert_eq!(s, 200);

        // Default deliver: GET writes into peer memory and returns empty body.
        let (s, h, body) = call(
            &app,
            "GET",
            "/b/kv/rdma",
            signed_headers("GET", "/b/kv/rdma", &[], extra.clone()),
            vec![],
        )
        .await;
        assert_eq!(s, 200, "{}", String::from_utf8_lossy(&body));
        assert_eq!(h.get("x-amz-rdma-reply").unwrap(), "200");
        assert_eq!(
            h.get("x-amz-rdma-bytes-transferred").unwrap(),
            payload.len().to_string().as_str()
        );
        assert!(body.is_empty());
        assert_eq!(slot, payload);

        // ignore -> normal HTTP fallback body without RDMA reply headers.
        let (s, _, _) = call(
            &app,
            "POST",
            "/_mock/rdma_sim",
            json_headers(),
            br#"{"rules":[{"id":"ignore","op":"GET","behavior":"ignore"}]}"#.to_vec(),
        )
        .await;
        assert_eq!(s, 200);
        let (s, h, body) = call(
            &app,
            "GET",
            "/b/kv/rdma",
            signed_headers("GET", "/b/kv/rdma", &[], extra.clone()),
            vec![],
        )
        .await;
        assert_eq!(s, 200);
        assert!(h.get("x-amz-rdma-reply").is_none());
        assert_eq!(body, payload);

        // short -> fewer bytes transferred and partial slot write.
        slot.fill(0);
        let (s, _, _) = call(
            &app,
            "POST",
            "/_mock/rdma_sim",
            json_headers(),
            br#"{"rules":[{"id":"short","op":"GET","behavior":"short"}]}"#.to_vec(),
        )
        .await;
        assert_eq!(s, 200);
        let (s, h, _) = call(
            &app,
            "GET",
            "/b/kv/rdma",
            signed_headers("GET", "/b/kv/rdma", &[], extra.clone()),
            vec![],
        )
        .await;
        assert_eq!(s, 200);
        assert_eq!(
            h.get("x-amz-rdma-bytes-transferred").unwrap(),
            (payload.len() - 1).to_string().as_str()
        );
        assert_eq!(&slot[..payload.len() - 1], &payload[..payload.len() - 1]);
        assert_eq!(slot[payload.len() - 1], 0);

        // refuse -> explicit decline status with x-amz-rdma-reply.
        let (s, _, _) = call(
            &app,
            "POST",
            "/_mock/rdma_sim",
            json_headers(),
            br#"{"rules":[{"id":"refuse","op":"GET","behavior":"refuse","status":403}]}"#.to_vec(),
        )
        .await;
        assert_eq!(s, 200);
        let (s, h, _) = call(
            &app,
            "GET",
            "/b/kv/rdma",
            signed_headers("GET", "/b/kv/rdma", &[], extra.clone()),
            vec![],
        )
        .await;
        assert_eq!(s, 403);
        assert_eq!(h.get("x-amz-rdma-reply").unwrap(), "403");

        // Clear rules; PUT multipart part reads bytes from peer memory.
        let (s, _, _) = call(&app, "DELETE", "/_mock/rdma_sim", HeaderMap::new(), vec![]).await;
        assert_eq!(s, 200);
        let (s, _, body) = call(
            &app,
            "POST",
            "/b/kv/rdma-part?uploads=",
            signed_headers("POST", "/b/kv/rdma-part?uploads=", &[], BTreeMap::new()),
            vec![],
        )
        .await;
        assert_eq!(s, 200);
        let xml = String::from_utf8_lossy(&body);
        let uid = xml
            .split("<UploadId>")
            .nth(1)
            .and_then(|s| s.split("</UploadId>").next())
            .unwrap()
            .to_string();
        let part_addr = slot.as_mut_ptr() as usize;
        slot.copy_from_slice(&payload);
        let path = format!("/b/kv/rdma-part?partNumber=1&uploadId={uid}");
        let (s, h, _) = call(
            &app,
            "PUT",
            &path,
            signed_headers("PUT", &path, &[], nixl_headers(part_addr, payload.len())),
            vec![],
        )
        .await;
        assert_eq!(s, 200);
        assert_eq!(h.get("x-amz-rdma-reply").unwrap(), "200");
        assert_eq!(
            h.get("x-amz-rdma-bytes-transferred").unwrap(),
            payload.len().to_string().as_str()
        );
        let stored = _store.get("b", "kv/rdma-part");
        assert!(stored.is_none(), "part is only committed on complete");
    }

    #[tokio::test]
    async fn error_body_request_id_matches_header_and_is_unique() {
        let (app, _store) = build_app(false, None);
        let h = signed_headers("GET", "/b/kv/missing", &[], BTreeMap::new());
        let (s, rh, b) = call(&app, "GET", "/b/kv/missing", h, vec![]).await;
        assert_eq!(s, 404);
        let body = String::from_utf8_lossy(&b).to_string();
        let rid1 = rh
            .get("x-amz-request-id")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(
            body.contains(&format!("<RequestId>{rid1}</RequestId>")),
            "{body}"
        );
        assert!(!body.contains("<RequestId>mocks3</RequestId>"));
        let h = signed_headers("GET", "/b/kv/missing", &[], BTreeMap::new());
        let (_, rh2, _) = call(&app, "GET", "/b/kv/missing", h, vec![]).await;
        let rid2 = rh2.get("x-amz-request-id").unwrap().to_str().unwrap();
        assert_ne!(rid1, rid2);
    }

    #[tokio::test]
    async fn delete_objects_requires_only_per_key_delete_object_grant() {
        use crate::iam::{Account, Auth, Policy};
        let policy = Policy::parse(
            r#"{"Version":"2012-10-17","Statement":[{"Effect":"Allow","Action":"s3:DeleteObject","Resource":"arn:aws:s3:::b/*"}]}"#,
        )
        .unwrap();
        let auth = Auth {
            accounts: vec![Account {
                access_key: TEST_ACCESS_KEY.into(),
                secret_key: TEST_SECRET_KEY.into(),
                policy,
            }],
            enforce: true,
        };
        let store = Arc::new(MockStore::new(None, Arc::new(FaultEngine::new())));
        store.put("b", "kv/x", b"1".to_vec(), BTreeMap::new());
        let app = router(Arc::new(AppState::with_auth(
            store.clone(),
            false,
            auth,
            "us-east-1".into(),
        )));
        let body = b"<Delete><Object><Key>kv/x</Key></Object></Delete>".to_vec();
        let mut h = signed_headers("POST", "/b?delete=", &body, BTreeMap::new());
        h.insert("content-md5", "abc".parse().unwrap());
        let (s, _, b) = call(&app, "POST", "/b?delete=", h, body).await;
        assert_eq!(s, 200, "{}", String::from_utf8_lossy(&b));
        assert!(String::from_utf8_lossy(&b).contains("<Deleted><Key>kv/x</Key></Deleted>"));
        assert!(store.get_ref("b", "kv/x").is_none());
    }

    #[tokio::test]
    async fn faults_and_stats_cover_single_delete_multipart_post_and_batch_keys() {
        let (app, store) = build_app(true, None);
        store.put("b", "kv/k1", b"1".to_vec(), BTreeMap::new());
        store.put("b", "kv/k2", b"2".to_vec(), BTreeMap::new());

        // Single DELETE fault + stats.
        let rules = r#"{"rules":[{"id":"del","op":"DELETE","key":"kv/k1","status":503,"code":"SlowDown","times":1}]}"#;
        assert_eq!(
            admin(&app, "POST", "/_mock/faults", Some(rules)).await.0,
            200
        );
        let (s, _, b) = call(&app, "DELETE", "/b/kv/k1", HeaderMap::new(), vec![]).await;
        assert_eq!(s, 503, "{}", String::from_utf8_lossy(&b));
        assert_eq!(store.stats.snapshot().ops["DELETE"].count, 1);
        assert_eq!(store.stats.snapshot().ops["DELETE"].errors, 1);
        admin(&app, "DELETE", "/_mock/faults", None).await;
        assert_eq!(
            call(&app, "DELETE", "/b/kv/k1", HeaderMap::new(), vec![])
                .await
                .0,
            204
        );
        assert_eq!(store.stats.snapshot().ops["DELETE"].count, 2);

        // Multipart POST fault + stats.
        let rules = r#"{"rules":[{"id":"mp","op":"POST","key":"kv/mp","status":500,"code":"InternalError","times":1}]}"#;
        assert_eq!(
            admin(&app, "POST", "/_mock/faults", Some(rules)).await.0,
            200
        );
        let (s, _, _) = call(&app, "POST", "/b/kv/mp?uploads", HeaderMap::new(), vec![]).await;
        assert_eq!(s, 500);
        assert_eq!(store.stats.snapshot().ops["POST"].count, 1);
        admin(&app, "DELETE", "/_mock/faults", None).await;
        assert_eq!(
            call(&app, "POST", "/b/kv/mp?uploads", HeaderMap::new(), vec![])
                .await
                .0,
            200
        );
        assert_eq!(store.stats.snapshot().ops["POST"].count, 2);

        // DeleteObjects evaluates DELETE rules per key (second key matches).
        store.put("b", "kv/k1", b"1".to_vec(), BTreeMap::new());
        store.put("b", "kv/k2", b"2".to_vec(), BTreeMap::new());
        let rules =
            r#"{"rules":[{"id":"d2","op":"DELETE","key":"kv/k2","status":503,"code":"SlowDown"}]}"#;
        assert_eq!(
            admin(&app, "POST", "/_mock/faults", Some(rules)).await.0,
            200
        );
        let body =
            b"<Delete><Object><Key>kv/k1</Key></Object><Object><Key>kv/k2</Key></Object></Delete>"
                .to_vec();
        let mut h = HeaderMap::new();
        h.insert("content-md5", "abc".parse().unwrap());
        let (s, _, b) = call(&app, "POST", "/b?delete=", h, body).await;
        assert_eq!(s, 200);
        let xml = String::from_utf8_lossy(&b);
        assert!(xml.contains("<Deleted><Key>kv/k1</Key></Deleted>"), "{xml}");
        assert!(
            xml.contains("<Error><Key>kv/k2</Key><Code>SlowDown</Code>"),
            "{xml}"
        );
        assert!(store.get_ref("b", "kv/k1").is_none());
        assert!(store.get_ref("b", "kv/k2").is_some());
        assert_eq!(store.stats.snapshot().ops["DELETE"].count, 3);
    }

    #[tokio::test]
    async fn list_emits_last_modified_and_common_prefixes() {
        let (app, _store) = build_app(true, None);
        for key in ["kv/rootfile", "kv/dir1/x", "kv/dir1/y"] {
            assert_eq!(
                call(
                    &app,
                    "PUT",
                    &format!("/b/{key}"),
                    HeaderMap::new(),
                    b"x".to_vec()
                )
                .await
                .0,
                200
            );
        }
        let (s, _, b) = call(
            &app,
            "GET",
            "/b?list-type=2&prefix=kv%2F&delimiter=%2F",
            HeaderMap::new(),
            vec![],
        )
        .await;
        assert_eq!(s, 200);
        let xml = String::from_utf8_lossy(&b);
        assert!(xml.contains("<Key>kv/rootfile</Key>"), "{xml}");
        assert!(
            xml.contains("<CommonPrefixes><Prefix>kv/dir1/</Prefix></CommonPrefixes>"),
            "{xml}"
        );
        assert!(xml.contains("<LastModified>20"), "{xml}");
        assert!(xml.contains("Z</LastModified>"), "{xml}");
        assert!(!xml.contains("<Key>kv/dir1/x</Key>"), "{xml}");
    }
}
