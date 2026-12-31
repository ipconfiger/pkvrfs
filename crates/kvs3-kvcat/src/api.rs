use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc as StdArc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::{MatchedPath, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use kvs3_common::ns::Descriptor;
use kvs3_common::proto::*;
use serde_json::{json, Value};

use crate::state::{real_now_ms, HeartbeatExt, HeartbeatReply, KvcatState};

pub struct AppState {
    pub state: Arc<KvcatState>,
}

pub type Shared = Arc<AppState>;

pub fn router(state: Shared) -> Router {
    Router::new()
        .route("/v1/healthz", get(healthz))
        .route("/metrics", get(metrics))
        .route("/v1/readyz", get(readyz))
        .route("/v1/ns/{ns}/snapshot", get(snapshot))
        .route("/v1/ns/{ns}/delta", get(delta))
        .route("/v1/ns/{ns}/claim", post(claim))
        .route("/v1/ns/{ns}/claim/release", post(release_claim))
        .route("/v1/ns/{ns}/publish", post(publish))
        .route("/v1/ns/{ns}/segmap", post(segmap))
        .route("/v1/ns/{ns}/report", post(report))
        .route("/v1/ns/{ns}/register", post(register))
        .route("/v1/instances/{id}/heartbeat", post(heartbeat))
        .route("/v1/epoch", get(epoch_info))
        .route("/v1/admin/instances", get(admin_instances))
        .route("/v1/admin/rules", get(admin_get_rules).put(admin_put_rules))
        .route("/v1/admin/instances/{id}/flags", post(set_flags))
        .route("/v1/admin/epoch/bump", post(bump_epoch))
        .route("/v1/admin/ns/{ns}/retire", post(retire))
        .route("/v1/admin/ns/{ns}/restore", post(restore_ns))
        .route("/v1/admin/ns/{ns}/rollback", post(rollback))
        .route("/v1/admin/none_hash/reset", post(none_hash_reset))
        .route("/v1/admin/gc/retry", post(gc_retry))
        .with_state(state.clone())
        .layer(axum::extract::DefaultBodyLimit::max(8 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(state.clone(), role_mw))
        .layer(middleware::from_fn_with_state(state, metrics_mw))
}

/// Admin-only router for a separate `admin_listen` socket (SE-03).
pub fn admin_router(state: Shared) -> Router {
    Router::new()
        .route("/v1/healthz", get(healthz))
        .route("/v1/readyz", get(readyz))
        .route("/metrics", get(metrics))
        .route("/v1/epoch", get(epoch_info))
        .route("/v1/admin/instances", get(admin_instances))
        .route("/v1/admin/rules", get(admin_get_rules).put(admin_put_rules))
        .route("/v1/admin/instances/{id}/flags", post(set_flags))
        .route("/v1/admin/epoch/bump", post(bump_epoch))
        .route("/v1/admin/ns/{ns}/retire", post(retire))
        .route("/v1/admin/ns/{ns}/restore", post(restore_ns))
        .route("/v1/admin/ns/{ns}/rollback", post(rollback))
        .route("/v1/admin/none_hash/reset", post(none_hash_reset))
        .route("/v1/admin/gc/retry", post(gc_retry))
        .with_state(state)
}

async fn role_mw(State(st): State<Shared>, req: Request, next: Next) -> Response {
    use crate::lease::Role;
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| "other".to_string());
    if matches!(route.as_str(), "/v1/healthz" | "/v1/readyz" | "/metrics") {
        return next.run(req).await;
    }
    // SE-03 trust boundary: authenticate before revealing role or leader
    // address/holder in 421/503 responses.
    if route.starts_with("/v1/admin/") {
        if let Err(r) = check_admin_auth(&st, req.headers()) {
            return r;
        }
    } else if let Err(r) = check_auth(&st, req.headers()) {
        return r;
    }
    let is_read = matches!(
        route.as_str(),
        "/v1/ns/{ns}/snapshot" | "/v1/ns/{ns}/delta" | "/v1/ns/{ns}/segmap" | "/v1/epoch"
    );
    let role = st.state.lease_state.role();
    match role {
        Role::Active => next.run(req).await,
        Role::Loading => gate_error((503, "loading")),
        Role::Standby => {
            let body = json!({
                "error": "not_leader",
                "leader": st.state.lease_state.addr(),
                "holder": st.state.lease_state.holder(),
            });
            let mut resp = (StatusCode::MISDIRECTED_REQUEST, Json(body)).into_response();
            resp.headers_mut()
                .insert("retry-after", HeaderValue::from_static("1"));
            resp
        }
        Role::Suspended => {
            if is_read {
                next.run(req).await
            } else {
                gate_error((503, "lease_expired"))
            }
        }
        Role::Draining => gate_error((503, "draining")),
    }
}

async fn metrics_mw(State(st): State<Shared>, req: Request, next: Next) -> Response {
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| "other".to_string());
    let start = std::time::Instant::now();
    let resp = next.run(req).await;
    let status = resp.status().as_u16();
    st.state
        .metrics
        .http
        .observe(&route, status, start.elapsed());
    resp
}

fn gate_error(e: (u16, &'static str)) -> Response {
    let mut resp = json_error(e.0, e.1, e.1);
    resp.headers_mut()
        .insert("retry-after", HeaderValue::from_static("1"));
    resp
}

fn json_error(status: u16, code: &str, message: &str) -> Response {
    let st = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (st, Json(ErrorBody::new(code, message))).into_response()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
}

fn check_token_any(expected: &[Option<&str>], headers: &HeaderMap) -> Result<(), Response> {
    let active: Vec<&str> = expected.iter().filter_map(|t| *t).collect();
    if active.is_empty() {
        return Ok(());
    }
    let ok = bearer_token(headers)
        .map(|got| {
            active
                .iter()
                .any(|tok| constant_time_eq(got.as_bytes(), tok.as_bytes()))
        })
        .unwrap_or(false);
    if !ok {
        return Err(json_error(
            401,
            "unauthorized",
            "missing or invalid bearer token",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Principal {
    Instance(String),
    Shared,
}

fn instance_token_expected(key: &[u8], instance: &str) -> String {
    crate::secret::instance_token(key, instance)
}

fn check_auth(st: &Shared, headers: &HeaderMap) -> Result<Principal, Response> {
    let mode = st.state.cfg.parsed_features.instance_tokens.as_str();
    let got = bearer_token(headers);
    let active = st.state.auth_tokens();
    if active.is_empty() && mode != "require" {
        return Ok(Principal::Shared);
    }
    let shared_ok = got
        .map(|g| {
            active
                .iter()
                .any(|tok| constant_time_eq(g.as_bytes(), tok.as_bytes()))
        })
        .unwrap_or(false);
    if mode != "off" {
        let inst = headers
            .get("x-kvs3-instance")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !inst.is_empty() {
            let keys = st.state.fleet_keys();
            if let Some(g) = got {
                for k in &keys {
                    let exp = instance_token_expected(k.as_bytes(), inst);
                    if constant_time_eq(g.as_bytes(), exp.as_bytes()) {
                        return Ok(Principal::Instance(inst.to_string()));
                    }
                }
            }
        }
    }
    // Shared tokens are rejected in require mode; accept mode allows both.
    if mode != "require" && shared_ok {
        return Ok(Principal::Shared);
    }
    Err(json_error(
        401,
        "unauthorized",
        "missing or invalid bearer token",
    ))
}

/// AV-09: Principal::Instance(id) may only act as that instance; mismatch is
/// fatal (403 identity_mismatch).
fn verify_identity(principal: &Principal, expected: Option<&str>) -> Result<(), Response> {
    if let Principal::Instance(id) = principal {
        if let Some(exp) = expected {
            if exp != id {
                kvs3_common::obs::log_event(
                    "identity_mismatch",
                    "error",
                    &kvs3_common::obs::LogCtx::default(),
                    "request instance does not match token identity",
                    &[("token_instance", id.as_str()), ("request_instance", exp)],
                );
                return Err((
                    StatusCode::FORBIDDEN,
                    Json(json!({"error": "identity_mismatch"})),
                )
                    .into_response());
            }
        }
    }
    Ok(())
}

fn duplicate_instance_response() -> Response {
    (
        StatusCode::CONFLICT,
        Json(json!({"error": "duplicate_instance"})),
    )
        .into_response()
}

fn check_admin_auth(st: &Shared, headers: &HeaderMap) -> Result<(), Response> {
    let toks = st.state.admin_tokens();
    let refs: Vec<Option<&str>> = toks.iter().map(|s| Some(s.as_str())).collect();
    check_token_any(&refs, headers)
}

async fn healthz() -> Json<Value> {
    Json(json!({"status": "ok"}))
}

async fn readyz(State(st): State<Shared>) -> Response {
    let body = st.state.boot.ready_status(&st.state);
    let status = if body.ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, Json(body)).into_response()
}

async fn metrics(State(st): State<Shared>) -> Response {
    let text = st.state.prometheus_metrics();
    let mut resp = Response::new(axum::body::Body::from(text));
    resp.headers_mut()
        .insert("content-type", "text/plain; version=0.0.4".parse().unwrap());
    resp
}

async fn admit_lane(st: &Shared, lane: &str) -> Option<tokio::sync::OwnedSemaphorePermit> {
    match lane {
        "write" => st.state.lanes.write.enter().await,
        "read" => st.state.lanes.read.enter().await,
        "bulk" => st.state.lanes.bulk.enter().await,
        _ => st.state.lanes.admin.enter().await,
    }
}

fn overload_resp(st: &Shared, lane: &str) -> Response {
    st.state.note_overload(lane);
    let mut resp = json_error(503, "overloaded", "kvcat overloaded");
    resp.headers_mut()
        .insert("retry-after", HeaderValue::from_static("1"));
    resp
}

fn check_strict_ns(st: &Shared, ns: &str) -> Result<(), Response> {
    if st.state.cfg.parsed_features.strict_ns && !st.state.knows_ns(ns) {
        return Err(json_error(404, "unknown_ns", "namespace is not registered"));
    }
    Ok(())
}

fn ensure_write_ns(st: &Shared, ns: &str, now: u64) -> Result<(), Response> {
    if !st.state.try_ensure_ns_rotated(ns, now) {
        return Err(json_error(409, "ns_limit", "namespace limit reached"));
    }
    Ok(())
}

async fn snapshot(
    State(st): State<Shared>,
    Path(ns): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let principal = match check_auth(&st, &headers) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let _lane = match admit_lane(&st, "bulk").await {
        Some(p) => p,
        None => return overload_resp(&st, "bulk"),
    };
    if let Err(e) = st.state.boot.check_read(&ns) {
        return gate_error(e);
    }
    if let Err(r) = check_strict_ns(&st, &ns) {
        return r;
    }
    if let Err(r) = verify_identity(&principal, q.get("instance").map(|s| s.as_str())) {
        return r;
    }
    let now = real_now_ms();
    if !st.state.knows_ns(&ns) {
        // SE-02 §4: unknown namespaces do not create directory entries on read
        // routes; return an empty snapshot (seq=0) without touching state.
        let newer_than = q
            .get("newer_than")
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        if newer_than > 0 {
            st.state.metrics.snapshot_request(&ns, "not_modified");
            return StatusCode::NOT_MODIFIED.into_response();
        }
        let want_bf16 = q.get("filter").map(|s| s.as_str()) == Some("bf16")
            && st.state.cfg.parsed_features.filter_bf16
            && q.get("format").map(|s| s.as_str()) != Some("json");
        if want_bf16 {
            let timeline = st.state.timeline.load(Ordering::Relaxed);
            if let Ok(empty) = crate::bf16::Bf16::build(&[]) {
                let bytes = crate::bf16::encode_snapshot_bf16(&ns, 0, 0, now, timeline, &empty);
                let mut resp = Response::new(axum::body::Body::from(bytes));
                resp.headers_mut()
                    .insert("content-type", "application/octet-stream".parse().unwrap());
                st.state.metrics.snapshot_request(&ns, "ok");
                return resp;
            }
        }
        if q.get("format").map(|s| s.as_str()) == Some("json") {
            let snap = Snapshot {
                ns: ns.clone(),
                seq: 0,
                keys: 0,
                filter: None,
                built_at_ms: now,
            };
            st.state.metrics.snapshot_request(&ns, "ok");
            return Json(snap).into_response();
        }
        let bytes = kvs3_common::snapfmt::encode_snapshot_binary_parts(&ns, 0, 0, now, None)
            .unwrap_or_default();
        let mut resp = Response::new(axum::body::Body::from(bytes));
        resp.headers_mut()
            .insert("content-type", "application/octet-stream".parse().unwrap());
        st.state.metrics.snapshot_request(&ns, "ok");
        return resp;
    }
    st.state.ensure_ns_rotated(&ns, now);
    let newer_than = q
        .get("newer_than")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    if newer_than > 0 {
        if let Some(c) = st.state.snapshot_cache_hit(&ns) {
            if c.seq <= newer_than {
                st.state.metrics.snapshot_request(&ns, "not_modified");
                return StatusCode::NOT_MODIFIED.into_response();
            }
        }
    }
    let want_bf16 = q.get("filter").map(|s| s.as_str()) == Some("bf16")
        && st.state.cfg.parsed_features.filter_bf16
        && q.get("format").map(|s| s.as_str()) != Some("json");
    if want_bf16 {
        return match st.state.snapshot_binary_bf16(&ns, now).await {
            Ok(binary) => {
                let mut resp = Response::new(axum::body::Body::from(binary));
                resp.headers_mut()
                    .insert("content-type", "application/octet-stream".parse().unwrap());
                st.state.metrics.snapshot_request(&ns, "ok");
                resp
            }
            Err(e) => {
                st.state.metrics.snapshot_request(&ns, "stale");
                json_error(503, "snapshot_failed", &e)
            }
        };
    }
    if q.get("format").map(|s| s.as_str()) == Some("json") {
        match st.state.snapshot_json(&ns, now).await {
            Ok(bytes) => {
                let mut resp = Response::new(axum::body::Body::from(bytes));
                resp.headers_mut()
                    .insert("content-type", "application/json".parse().unwrap());
                st.state.metrics.snapshot_request(&ns, "ok");
                resp
            }
            Err(e) => {
                st.state.metrics.snapshot_request(&ns, "stale");
                json_error(503, "snapshot_failed", &e)
            }
        }
    } else {
        match st.state.snapshot_binary(&ns, now).await {
            Ok(binary) => {
                // Cached bytes are Bytes: this move is O(1), no buffer copy.
                let mut resp = Response::new(axum::body::Body::from(binary));
                resp.headers_mut()
                    .insert("content-type", "application/octet-stream".parse().unwrap());
                st.state.metrics.snapshot_request(&ns, "ok");
                resp
            }
            Err(e) => {
                st.state.metrics.snapshot_request(&ns, "stale");
                json_error(503, "snapshot_failed", &e)
            }
        }
    }
}

fn parse_u64_param(
    q: &HashMap<String, String>,
    name: &str,
    code: &str,
) -> Result<Option<u64>, Response> {
    match q.get(name) {
        Some(v) => v
            .parse::<u64>()
            .map(Some)
            .map_err(|_| json_error(400, code, &format!("{name} must be an unsigned integer"))),
        None => Ok(None),
    }
}

static ANON_POLL: AtomicU64 = AtomicU64::new(0);

struct PollGuard {
    state: StdArc<KvcatState>,
    key: String,
}
impl Drop for PollGuard {
    fn drop(&mut self) {
        self.state.release_poll_slot(&self.key);
    }
}

async fn delta(
    State(st): State<Shared>,
    Path(ns): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let principal = match check_auth(&st, &headers) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let _lane = match admit_lane(&st, "read").await {
        Some(p) => p,
        None => return overload_resp(&st, "read"),
    };
    if let Err(e) = st.state.boot.check_read(&ns) {
        return gate_error(e);
    }
    if let Err(r) = check_strict_ns(&st, &ns) {
        return r;
    }
    let now = real_now_ms();
    let since = match parse_u64_param(&q, "since", "invalid_since") {
        Ok(Some(v)) => v,
        Ok(None) => 0,
        Err(r) => return r,
    };
    let timeline_q = match parse_u64_param(&q, "timeline", "invalid_param") {
        Ok(v) => v.unwrap_or(0),
        Err(r) => return r,
    };
    let instance = q.get("instance").cloned().unwrap_or_default();
    if q.contains_key("instance") {
        if let Err(r) = verify_identity(&principal, Some(&instance)) {
            return r;
        }
    }
    let wait_ms = q
        .get("wait_ms")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
        .min(1000);
    let cur_tl = st.state.timeline.load(Ordering::Relaxed);
    if !st.state.knows_ns(&ns) {
        if since == 0 {
            return Json(crate::state::DeltaWire {
                timeline: cur_tl,
                seq: 0,
                adds: Vec::new(),
                removes: Vec::new(),
                tentative: Vec::new(),
            })
            .into_response();
        }
        return (
            StatusCode::GONE,
            Json(TooFarBehind {
                error: "too_far_behind".to_string(),
                oldest_seq: 0,
            }),
        )
            .into_response();
    }
    st.state.ensure_ns_rotated(&ns, now);
    if timeline_q != 0 && timeline_q != cur_tl {
        let safe = st.state.safe_seq_for(timeline_q);
        let safe_bounded = safe.min(u64::MAX - 1);
        if !st.state.timeline_acceptable(timeline_q) || safe == 0 || since > safe_bounded {
            return (
                StatusCode::GONE,
                Json(TooFarBehind {
                    error: "timeline_changed".to_string(),
                    oldest_seq: safe_bounded,
                }),
            )
                .into_response();
        }
    }
    let meta = st.state.ensure_ns_meta(&ns, now);
    let mut rx = meta.wake.subscribe();
    let v0 = *rx.borrow_and_update();
    let inst_ref = if instance.is_empty() {
        None
    } else {
        Some(instance.as_str())
    };
    let d = match st.state.delta_wire(&ns, since, inst_ref, now) {
        Ok(d) => d,
        Err(t) => return (StatusCode::GONE, Json(t)).into_response(),
    };
    if wait_ms == 0 || d.seq > since {
        return Json(d).into_response();
    }
    let slot_key = if instance.is_empty() {
        format!("anon-{}", ANON_POLL.fetch_add(1, Ordering::Relaxed))
    } else {
        instance.clone()
    };
    if !st.state.acquire_poll_slot(&slot_key) {
        return Json(d).into_response();
    }
    let _guard = PollGuard {
        state: st.state.clone(),
        key: slot_key,
    };
    let end = Instant::now() + Duration::from_millis(wait_ms);
    loop {
        let changed = tokio::select! {
            r = rx.changed() => r.is_ok(),
            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(end)) => false,
        };
        if !changed {
            break;
        }
        let v = *rx.borrow_and_update();
        if v.seq > since || v.gone != v0.gone || v.timeline != v0.timeline {
            let coalesce = Instant::now() + Duration::from_millis(100);
            let until = end.min(coalesce);
            let _ =
                tokio::time::timeout_at(tokio::time::Instant::from_std(until), rx.changed()).await;
            break;
        }
    }
    let now2 = real_now_ms();
    match st.state.delta_wire(&ns, since, inst_ref, now2) {
        Ok(d2) => Json(d2).into_response(),
        Err(t) => (StatusCode::GONE, Json(t)).into_response(),
    }
}

#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default)]
struct ClaimExt {
    boot_id: String,
    est_ms: u64,
}

fn canonical_key_ok(key: &str, parent_ok: bool) -> bool {
    if parent_ok && (key == "-" || key.is_empty()) {
        return true;
    }
    kvs3_common::key::KeyId::parse_kid(key).is_ok()
}

/// SE-02 boundary validation: strict_parse returns 400 unchanged; non-strict
/// skips invalid elements and counts strict_would_reject_total{route}.
fn reject_element(st: &Shared, route: &str, reason: &'static str) -> Option<Response> {
    if st.state.cfg.parsed_features.strict_parse {
        Some(json_error(400, "invalid_request", reason))
    } else {
        st.state.metrics.strict_would_reject(route);
        None
    }
}

fn meta_issue(st: &Shared, ns: &str, o: &kvs3_common::proto::ObjMeta) -> Option<&'static str> {
    if !canonical_key_ok(&o.key, false) {
        return Some("non-canonical key id");
    }
    if !canonical_key_ok(&o.parent, true) {
        return Some("non-canonical parent key id");
    }
    if o.len == 0 || o.len > (1 << 30) {
        return Some("bad object len");
    }
    let row_bytes = st
        .state
        .ns_meta
        .read()
        .unwrap()
        .get(ns)
        .map(|m| m.row_bytes.load(std::sync::atomic::Ordering::Relaxed))
        .unwrap_or(0);
    if row_bytes > 0 && o.len as u64 != row_bytes {
        return Some("object len does not match ns row_bytes");
    }
    if !matches!(o.class.as_str(), "auto" | "session" | "shared") {
        return Some("unknown object class");
    }
    if !matches!(o.durability.as_str(), "" | "durable" | "temp") {
        return Some("unknown object durability");
    }
    if !st.state.cfg.parsed_features.segment_v1_unsafe
        && (!o.seg.is_empty() || o.seg_off != 0 || !o.mac.is_empty())
    {
        return Some("seg/seg_off/mac must be empty");
    }
    None
}

async fn claim(
    State(st): State<Shared>,
    Path(ns): Path<String>,
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> Response {
    let principal = match check_auth(&st, &headers) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let _lane = match admit_lane(&st, "write").await {
        Some(p) => p,
        None => return overload_resp(&st, "write"),
    };
    if let Err(e) = st.state.boot.check_write(&ns) {
        return gate_error(e);
    }
    let req: ClaimRequest = match serde_json::from_value(v.clone()) {
        Ok(r) => r,
        Err(e) => return json_error(400, "invalid_claim", &e.to_string()),
    };
    if let Err(r) = verify_identity(&principal, Some(&req.owner)) {
        return r;
    }
    let ext: ClaimExt = serde_json::from_value(v).unwrap_or_default();
    if req.keys.len() > 65_536 {
        return json_error(400, "too_many_keys", "claim supports at most 65536 keys");
    }
    let mut valid_keys: Vec<String> = Vec::with_capacity(req.keys.len());
    let mut slots: Vec<Option<String>> = Vec::with_capacity(req.keys.len());
    let mut seen_keys = std::collections::HashSet::new();
    for k in &req.keys {
        if canonical_key_ok(k, false) {
            if seen_keys.insert(k.clone()) {
                valid_keys.push(k.clone());
                slots.push(None);
            }
        } else {
            if let Some(r) = reject_element(&st, "/v1/ns/{ns}/claim", "non-canonical key id") {
                return r;
            }
            slots.push(Some("skipped".to_string()));
        }
    }
    if let Err(r) = check_strict_ns(&st, &ns) {
        return r;
    }
    if let Err(r) = ensure_write_ns(&st, &ns, real_now_ms()) {
        return r;
    }
    let valid_results = if st.state.write_gate_bits() != 0 {
        vec!["busy".to_string(); valid_keys.len()]
    } else {
        st.state.claim_full(
            &ns,
            &req.owner,
            &ext.boot_id,
            req.ttl_s,
            ext.est_ms,
            &valid_keys,
            real_now_ms(),
        )
    };
    let mut it = valid_results.into_iter();
    let results: Vec<String> = slots
        .into_iter()
        .map(|s| s.unwrap_or_else(|| it.next().unwrap_or_else(|| "skipped".to_string())))
        .collect();
    Json(ClaimResponse { results }).into_response()
}

async fn release_claim(
    State(st): State<Shared>,
    Path(ns): Path<String>,
    headers: HeaderMap,
    Json(req): Json<ReleaseRequest>,
) -> Response {
    let principal = match check_auth(&st, &headers) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let _lane = match admit_lane(&st, "write").await {
        Some(p) => p,
        None => return overload_resp(&st, "write"),
    };
    if let Err(e) = st.state.boot.check_write(&ns) {
        return gate_error(e);
    }
    if let Err(r) = verify_identity(&principal, Some(&req.owner)) {
        return r;
    }
    let mut valid_keys = Vec::with_capacity(req.keys.len());
    for k in &req.keys {
        if canonical_key_ok(k, false) {
            valid_keys.push(k.clone());
        } else if let Some(r) =
            reject_element(&st, "/v1/ns/{ns}/claim/release", "non-canonical key id")
        {
            return r;
        }
    }
    if let Err(r) = check_strict_ns(&st, &ns) {
        return r;
    }
    if let Err(r) = ensure_write_ns(&st, &ns, real_now_ms()) {
        return r;
    }
    let released = st.state.release_claims(&ns, &req.owner, &valid_keys);
    Json(ReleaseResponse { released }).into_response()
}

async fn epoch_info(State(st): State<Shared>, headers: HeaderMap) -> Response {
    let _principal = match check_auth(&st, &headers) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let _lane = match admit_lane(&st, "read").await {
        Some(p) => p,
        None => return overload_resp(&st, "read"),
    };
    if let Err(e) = st.state.boot.check_epoch() {
        return gate_error(e);
    }
    let (epoch, generation) = st.state.epoch_info();
    Json(EpochResponse { epoch, generation }).into_response()
}

async fn publish(
    State(st): State<Shared>,
    Path(ns): Path<String>,
    headers: HeaderMap,
    Json(req): Json<PublishRequest>,
) -> Response {
    let principal = match check_auth(&st, &headers) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let _lane = match admit_lane(&st, "write").await {
        Some(p) => p,
        None => return overload_resp(&st, "write"),
    };
    if let Err(e) = st.state.boot.check_write(&ns) {
        return gate_error(e);
    }
    if let Err(r) = verify_identity(&principal, Some(&req.owner)) {
        return r;
    }
    if req.objs.len() > 4_096 {
        return json_error(
            400,
            "too_many_objs",
            "publish supports at most 4096 objects",
        );
    }
    let mut valid_objs: Vec<kvs3_common::proto::ObjMeta> = Vec::with_capacity(req.objs.len());
    let mut skipped_invalid = 0u64;
    for o in &req.objs {
        if let Some(reason) = meta_issue(&st, &ns, o) {
            if let Some(r) = reject_element(&st, "/v1/ns/{ns}/publish", reason) {
                return r;
            }
            skipped_invalid += 1;
        } else {
            valid_objs.push(o.clone());
        }
    }
    let now = real_now_ms();
    if let Err(r) = check_strict_ns(&st, &ns) {
        return r;
    }
    if let Err(r) = ensure_write_ns(&st, &ns, now) {
        return r;
    }
    let (published, skipped, seq) = st.state.publish_with_seq(&ns, &req.owner, &valid_objs, now);
    let skipped = skipped + skipped_invalid;
    if published > 0 {
        let _ = crate::snapshot::flush_v2_journal_ns(&st.state, &ns, now).await;
    }
    let timeline = st.state.timeline.load(Ordering::Relaxed);
    Json(crate::state::PublishReply {
        published,
        skipped,
        seq,
        timeline,
    })
    .into_response()
}

async fn segmap(
    State(st): State<Shared>,
    Path(ns): Path<String>,
    headers: HeaderMap,
    Json(req): Json<SegMapRequest>,
) -> Response {
    let _principal = match check_auth(&st, &headers) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let _lane = match admit_lane(&st, "read").await {
        Some(p) => p,
        None => return overload_resp(&st, "read"),
    };
    if let Err(e) = st.state.boot.check_read(&ns) {
        return gate_error(e);
    }
    if let Err(r) = check_strict_ns(&st, &ns) {
        return r;
    }
    let mut valid_keys = Vec::with_capacity(req.keys.len());
    for k in &req.keys {
        if canonical_key_ok(k, false) {
            valid_keys.push(k.clone());
        } else if let Some(r) = reject_element(&st, "/v1/ns/{ns}/segmap", "non-canonical key id") {
            return r;
        }
    }
    let entries = st.state.segmap(&ns, &valid_keys);
    Json(SegMapResponse { entries }).into_response()
}

async fn report(
    State(st): State<Shared>,
    Path(ns): Path<String>,
    headers: HeaderMap,
    Json(req): Json<ReportRequest>,
) -> Response {
    let principal = match check_auth(&st, &headers) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let _lane = match admit_lane(&st, "write").await {
        Some(p) => p,
        None => return overload_resp(&st, "write"),
    };
    if let Err(e) = st.state.boot.check_write(&ns) {
        return gate_error(e);
    }
    if let Err(r) = check_strict_ns(&st, &ns) {
        return r;
    }
    if let Err(r) = verify_identity(&principal, Some(&req.instance)) {
        return r;
    }
    let mut filtered = req.clone();
    let mut had_invalid = false;
    let strict = st.state.cfg.parsed_features.strict_parse;
    filtered.access.retain(|k| {
        if canonical_key_ok(k, false) {
            true
        } else {
            if !strict {
                st.state.metrics.strict_would_reject("/v1/ns/{ns}/report");
            }
            had_invalid = true;
            false
        }
    });
    filtered.absent.retain(|a| {
        if canonical_key_ok(&a.key, false) {
            true
        } else {
            if !strict {
                st.state.metrics.strict_would_reject("/v1/ns/{ns}/report");
            }
            had_invalid = true;
            false
        }
    });
    filtered.corrupt.retain(|a| {
        if canonical_key_ok(&a.key, false) {
            true
        } else {
            if !strict {
                st.state.metrics.strict_would_reject("/v1/ns/{ns}/report");
            }
            had_invalid = true;
            false
        }
    });
    if had_invalid && st.state.cfg.parsed_features.strict_parse {
        return json_error(400, "invalid_request", "non-canonical key id");
    }
    Json(st.state.report(&ns, &filtered, real_now_ms())).into_response()
}

async fn register(
    State(st): State<Shared>,
    Path(ns): Path<String>,
    headers: HeaderMap,
    Json(req): Json<RegisterRequest>,
) -> Response {
    let principal = match check_auth(&st, &headers) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let _lane = match admit_lane(&st, "write").await {
        Some(p) => p,
        None => return overload_resp(&st, "write"),
    };
    let desc: Descriptor = match serde_json::from_value(req.descriptor.clone()) {
        Ok(d) => d,
        Err(e) => return json_error(400, "invalid_descriptor", &e.to_string()),
    };
    if let Err(e) = st.state.boot.check_write(&ns) {
        return gate_error(e);
    }
    if let Err(r) = verify_identity(&principal, Some(&req.instance)) {
        return r;
    }
    let resp = match st.state.try_register_with(&ns, &req, &desc) {
        Ok(r) => r,
        Err(_) => return duplicate_instance_response(),
    };
    if resp.status == "mismatch" {
        (StatusCode::CONFLICT, Json(resp)).into_response()
    } else {
        Json(resp).into_response()
    }
}

async fn heartbeat(
    State(st): State<Shared>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> Response {
    let principal = match check_auth(&st, &headers) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let _lane = match admit_lane(&st, "read").await {
        Some(p) => p,
        None => return overload_resp(&st, "read"),
    };
    if let Err(e) = st.state.boot.check_epoch() {
        return gate_error(e);
    }
    if let Err(r) = verify_identity(&principal, Some(&id)) {
        return r;
    }
    let req: HeartbeatRequest = match serde_json::from_value(v.clone()) {
        Ok(r) => r,
        Err(e) => return json_error(400, "invalid_heartbeat", &e.to_string()),
    };
    let ext: HeartbeatExt = serde_json::from_value(v).unwrap_or_default();
    let ns = if req.ns.is_empty() {
        "default"
    } else {
        &req.ns
    };
    if matches!(st.state.boot.gate_for(ns), crate::boot::Gate::Loading) {
        return gate_error((503, "loading"));
    }
    let mut resp: HeartbeatReply = match st.state.heartbeat_checked(&id, &req, &ext, real_now_ms())
    {
        Some(r) => r,
        None => return duplicate_instance_response(),
    };
    if matches!(
        st.state.boot.gate_for(ns),
        crate::boot::Gate::Failed | crate::boot::Gate::ReadOnly(_)
    ) {
        resp.base.write_enabled = false;
    }
    Json(resp).into_response()
}

async fn rollback(
    State(st): State<Shared>,
    Path(ns): Path<String>,
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> Response {
    if let Err(r) = check_admin_auth(&st, &headers) {
        return r;
    }
    let _lane = match admit_lane(&st, "admin").await {
        Some(p) => p,
        None => return overload_resp(&st, "admin"),
    };
    let generation = match v.get("generation").and_then(|x| x.as_u64()) {
        Some(g) => g,
        None => return json_error(400, "invalid_generation", "generation must be u64"),
    };
    let until_ms = match v.get("until_ms") {
        Some(x) => match x.as_u64() {
            Some(u) => Some(u),
            None => return json_error(400, "invalid_until", "until_ms must be u64"),
        },
        None => None,
    };
    let Some(store) = st.state.store.clone() else {
        return json_error(503, "unavailable", "no object store");
    };
    let now = real_now_ms();
    let t0 = Instant::now();
    match crate::persist2::runtime::rollback_ns(
        store,
        &st.state.cfg.kvcat_meta_bucket,
        &st.state.cfg.s3_bucket,
        &ns,
        generation,
        until_ms,
        now,
    )
    .await
    {
        Ok(loaded) => {
            let mut ns_state = crate::persist2::runtime::loaded_to_ns_state(&loaded, now);
            let new_seq = ns_state
                .seq
                .saturating_add(1_000_000_000)
                .max(now.saturating_mul(1000));
            ns_state.seq = new_seq;
            ns_state.reset_log(new_seq);
            ns_state.snapshot = None;
            ns_state.filter = None;
            ns_state.last_active_ms = now;
            let objects = ns_state.present_count;
            {
                let mut map = st.state.namespaces.write().unwrap();
                map.insert(ns.clone(), ns_state);
                st.state
                    .metrics
                    .namespaces
                    .store(map.len() as u64, Ordering::Relaxed);
            }
            st.state.forget_namespace_runtime(&ns);
            st.state.update_ns_stats(&ns, objects, new_seq, 0, 0);
            st.state.start_takeover_quarantine(now);
            st.state
                .record_timeline(loaded.manifest.timeline, loaded.manifest.fork_seq);
            *st.state.metrics.restore_seconds.lock().unwrap() = t0.elapsed().as_secs_f64();
            kvs3_common::obs::log_event(
                "restore_done",
                "info",
                &kvs3_common::obs::LogCtx::default(),
                "namespace rolled back from retained generation",
                &[
                    ("ns", ns.as_str()),
                    ("generation", &generation.to_string()),
                    ("last_seq", &loaded.last_seq.to_string()),
                ],
            );
            Json(json!({
                "ns": ns,
                "generation": generation,
                "last_seq": loaded.last_seq,
                "objects": objects,
                "timeline": loaded.manifest.timeline,
                "ok": true,
            }))
            .into_response()
        }
        Err(e) => {
            let status = if e.contains("not found") {
                404
            } else if e.contains("later than") {
                400
            } else {
                503
            };
            json_error(status, "rollback_failed", &e)
        }
    }
}

async fn none_hash_reset(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> Response {
    if let Err(r) = check_admin_auth(&st, &headers) {
        return r;
    }
    let _lane = match admit_lane(&st, "admin").await {
        Some(p) => p,
        None => return overload_resp(&st, "admin"),
    };
    match crate::admin::none_hash_reset(&st.state, &v, real_now_ms()).await {
        Ok(body) => Json(body).into_response(),
        Err((status, body)) => {
            let code = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST);
            (code, Json(body)).into_response()
        }
    }
}

async fn admin_instances(State(st): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = check_admin_auth(&st, &headers) {
        return r;
    }
    let _lane = match admit_lane(&st, "admin").await {
        Some(p) => p,
        None => return overload_resp(&st, "admin"),
    };
    let arb = st.state.arbiter.lock().unwrap();
    let now = real_now_ms();
    let mut out: Vec<Value> = Vec::new();
    let map = st.state.instances.read().unwrap();
    let mut ids: Vec<&String> = map.keys().collect();
    ids.sort();
    for id in ids {
        let i = &map[id];
        let (r, w, matched) = st.state.eval_rules(id, &st.state.cfg.s3_bucket, &i.ns, now);
        let m = arb.members.get(id);
        out.push(json!({
            "instance_id": id,
            "boot_id": i.boot_id,
            "ns": i.ns,
            "bucket": st.state.cfg.s3_bucket,
            "caps": i.caps,
            "last_heartbeat_ms": i.last_heartbeat_ms,
            "applied_seq": i.applied_seq,
            "read_offer_bytes_per_s": m.map(|x| x.offer).unwrap_or(0.0),
            "get_permits": m.map(|x| x.last_get_give).unwrap_or(None),
            "put_permits": m.map(|x| x.last_put_give).unwrap_or(None),
            "read_enabled": i.read_enabled && r,
            "write_enabled": i.write_enabled && w,
            "rules": matched,
        }));
    }
    Json(json!({"instances": out, "total": out.len()})).into_response()
}

async fn admin_get_rules(State(st): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = check_admin_auth(&st, &headers) {
        return r;
    }
    let _lane = match admit_lane(&st, "admin").await {
        Some(p) => p,
        None => return overload_resp(&st, "admin"),
    };
    Json(st.state.rules_snapshot()).into_response()
}

async fn admin_put_rules(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(v): Json<Value>,
) -> Response {
    if let Err(r) = check_admin_auth(&st, &headers) {
        return r;
    }
    let _lane = match admit_lane(&st, "admin").await {
        Some(p) => p,
        None => return overload_resp(&st, "admin"),
    };
    let expect_rev = v.get("expect_rev").and_then(|x| x.as_u64()).unwrap_or(0);
    let rules_val = match v.get("rules") {
        Some(r) => r.clone(),
        None => return json_error(400, "invalid_rules", "rules array required"),
    };
    let rules: Vec<crate::rules::Rule> = match serde_json::from_value(rules_val) {
        Ok(r) => r,
        Err(e) => return json_error(400, "invalid_rules", &e.to_string()),
    };
    let _guard = st.state.rules_lock.lock().await;
    let cur = st.state.rules_snapshot();
    if cur.rev != expect_rev {
        return json_error(409, "rev_mismatch", "expect_rev does not match");
    }
    let mut next = crate::rules::RuleSet {
        format: 1,
        rev: cur.rev.saturating_add(1),
        rules,
    };
    if let Err(e) = next.validate() {
        return json_error(400, "invalid_rules", &e);
    }
    let mut persisted = true;
    if let Some(store) = st.state.store.clone() {
        let meta_etag = crate::rules::RuleSet::load(
            &store,
            &st.state.cfg.kvcat_meta_bucket,
            &st.state.cfg.s3_bucket,
        )
        .await
        .ok()
        .flatten()
        .map(|(_, etag)| etag)
        .filter(|e| !e.is_empty());
        match next
            .store(
                &store,
                &st.state.cfg.kvcat_meta_bucket,
                &st.state.cfg.s3_bucket,
                meta_etag.as_deref(),
            )
            .await
        {
            Ok(kvs3_common::s3::CondPut::Written { .. }) => {}
            Ok(kvs3_common::s3::CondPut::Conflict) => {
                return json_error(409, "conflict", "RULES changed concurrently");
            }
            Ok(kvs3_common::s3::CondPut::Missing) => {
                if let Ok(kvs3_common::s3::CondPut::Written { .. }) = next
                    .store(
                        &store,
                        &st.state.cfg.kvcat_meta_bucket,
                        &st.state.cfg.s3_bucket,
                        None,
                    )
                    .await
                {
                } else {
                    return json_error(409, "conflict", "RULES create conflict");
                }
            }
            Err(_) => persisted = false,
        }
    }
    // Count matching active instances before swapping in (force guard is
    // advisory; response reports matched count).
    let now = real_now_ms();
    let active = st.state.instances.read().unwrap().len();
    let matched = {
        let imap = st.state.instances.read().unwrap();
        imap.iter()
            .filter(|(id, i)| {
                !next
                    .eval(id, &st.state.cfg.s3_bucket, &i.ns, now)
                    .2
                    .is_empty()
            })
            .count()
    };
    next.rev = cur.rev.saturating_add(1);
    st.state.replace_rules(next);
    Json(json!({"rev": cur.rev + 1, "matched": matched, "active": active, "persisted": persisted}))
        .into_response()
}

async fn set_flags(
    State(st): State<Shared>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<FlagsRequest>,
) -> Response {
    if let Err(r) = check_admin_auth(&st, &headers) {
        return r;
    }
    let _lane = match admit_lane(&st, "admin").await {
        Some(p) => p,
        None => return overload_resp(&st, "admin"),
    };
    match crate::admin::set_instance_flags(&st.state, &id, &req) {
        Ok((read_enabled, write_enabled)) => Json(
            json!({"status": "ok", "read_enabled": read_enabled, "write_enabled": write_enabled}),
        )
        .into_response(),
        Err(e) => json_error(404, "not_found", &e),
    }
}

async fn bump_epoch(State(st): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = check_admin_auth(&st, &headers) {
        return r;
    }
    let _lane = match admit_lane(&st, "admin").await {
        Some(p) => p,
        None => return overload_resp(&st, "admin"),
    };
    match crate::admin::bump_epoch(&st.state).await {
        Ok(epoch) => {
            let (_, generation) = st.state.epoch_info();
            Json(EpochResponse { epoch, generation }).into_response()
        }
        Err(e) => json_error(503, "persist_failed", &e),
    }
}

async fn restore_ns(
    State(st): State<Shared>,
    Path(ns): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_admin_auth(&st, &headers) {
        return r;
    }
    let _lane = match admit_lane(&st, "admin").await {
        Some(p) => p,
        None => return overload_resp(&st, "admin"),
    };
    if !st.state.knows_ns(&ns) {
        return json_error(404, "unknown_ns", "unknown namespace");
    }
    st.state.clear_ns_failed(&ns);
    if let Some(st_ns) = st.state.namespaces.write().unwrap().get_mut(&ns) {
        st_ns.truncated = None;
        st_ns.read_enabled = true;
        st_ns.write_enabled = true;
    }
    st.state.boot.put_ns(
        &ns,
        crate::boot::NsLoad {
            gate: crate::boot::Gate::Ready,
            truncated: None,
            attempts: 1,
            next_at_ms: 0,
            first_at_ms: real_now_ms(),
        },
        Some(&st.state.ns_stat(&ns)),
    );
    Json(json!({"status": "restored", "ns": ns})).into_response()
}

async fn gc_retry(State(st): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = check_admin_auth(&st, &headers) {
        return r;
    }
    let _lane = match admit_lane(&st, "admin").await {
        Some(p) => p,
        None => return overload_resp(&st, "admin"),
    };
    // CP-12: clear all backoff and re-insert retry keys into the due indexes
    // so the next GC tick actually retries them (clearing only the map would
    // leave tombstones parked at a future Tomb.at_ms).
    let now = real_now_ms();
    let max_grace = st
        .state
        .cfg
        .grace_s
        .max(st.state.cfg.temp_grace_s)
        .saturating_mul(1000);
    let due_at = now.saturating_sub(max_grace.saturating_add(1));
    let mut cleared = 0u64;
    let mut map = st.state.namespaces.write().unwrap();
    for s in map.values_mut() {
        let retries: Vec<(String, crate::state::GcRetryState)> = s.gc_retry.drain().collect();
        for (key, prev) in retries {
            cleared += 1;
            if prev.next_at_ms > 0 {
                s.gc_retry_due.remove(&(prev.next_at_ms, key.clone()));
            }
            if let Some(o) = s.objs.get(&key) {
                if let crate::state::ObjState::Tomb { at_ms } = o.state {
                    let dur = o.durability;
                    s.due_remove_for(&key, at_ms, dur);
                    if let Some(o) = s.objs.get_mut(&key) {
                        if let crate::state::ObjState::Tomb { at_ms: a } = &mut o.state {
                            *a = due_at;
                        }
                    }
                    s.due_insert_for(&key, due_at, dur);
                }
            }
        }
        s.gc_retry_due.clear();
    }
    Json(json!({"status": "ok", "retried": cleared})).into_response()
}

async fn retire(State(st): State<Shared>, Path(ns): Path<String>, headers: HeaderMap) -> Response {
    if let Err(r) = check_admin_auth(&st, &headers) {
        return r;
    }
    let _lane = match admit_lane(&st, "admin").await {
        Some(p) => p,
        None => return overload_resp(&st, "admin"),
    };
    let now = real_now_ms();
    let (tombstoned, seq) = st.state.retire_with_seq(&ns, now);
    let durable = st
        .state
        .persisted_state_seq(&ns)
        .map(|p| p >= seq)
        .unwrap_or(false);
    Json(json!({"tombstoned": tombstoned, "seq": seq, "durable": durable})).into_response()
}

#[cfg(test)]
#[path = "tests/api.rs"]
mod tests;
