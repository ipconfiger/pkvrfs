use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{MatchedPath, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use kvs3_common::ns::Descriptor;
use kvs3_common::proto::*;
use serde_json::{json, Value};

use crate::state::{real_now_ms, KvcatState};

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
        .route("/v1/admin/instances/{id}/flags", post(set_flags))
        .route("/v1/admin/epoch/bump", post(bump_epoch))
        .route("/v1/admin/ns/{ns}/retire", post(retire))
        .with_state(state.clone())
        .layer(middleware::from_fn_with_state(state, metrics_mw))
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

fn check_token(expected: Option<&str>, headers: &HeaderMap) -> Result<(), Response> {
    if let Some(tok) = expected {
        let ok = bearer_token(headers)
            .map(|got| constant_time_eq(got.as_bytes(), tok.as_bytes()))
            .unwrap_or(false);
        if !ok {
            return Err(json_error(
                401,
                "unauthorized",
                "missing or invalid bearer token",
            ));
        }
    }
    Ok(())
}

fn check_auth(st: &Shared, headers: &HeaderMap) -> Result<(), Response> {
    check_token(st.state.cfg.auth_token.as_deref(), headers)
}

fn check_admin_auth(st: &Shared, headers: &HeaderMap) -> Result<(), Response> {
    check_token(st.state.cfg.admin_token.as_deref(), headers)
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

async fn snapshot(
    State(st): State<Shared>,
    Path(ns): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_auth(&st, &headers) {
        return r;
    }
    if let Err(e) = st.state.boot.check_read(&ns) {
        return gate_error(e);
    }
    let now = real_now_ms();
    st.state.ensure_ns_rotated(&ns, now);
    if q.get("format").map(|s| s.as_str()) == Some("json") {
        match st.state.snapshot_json(&ns, now).await {
            Ok(bytes) => {
                let mut resp = Response::new(axum::body::Body::from(bytes));
                resp.headers_mut()
                    .insert("content-type", "application/json".parse().unwrap());
                resp
            }
            Err(e) => json_error(503, "snapshot_failed", &e),
        }
    } else {
        match st.state.snapshot_binary(&ns, now).await {
            Ok(binary) => {
                // Cached bytes are Bytes: this move is O(1), no buffer copy.
                let mut resp = Response::new(axum::body::Body::from(binary));
                resp.headers_mut()
                    .insert("content-type", "application/octet-stream".parse().unwrap());
                resp
            }
            Err(e) => json_error(503, "snapshot_failed", &e),
        }
    }
}

async fn delta(
    State(st): State<Shared>,
    Path(ns): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_auth(&st, &headers) {
        return r;
    }
    if let Err(e) = st.state.boot.check_read(&ns) {
        return gate_error(e);
    }
    st.state.ensure_ns_rotated(&ns, real_now_ms());
    let since = match q.get("since") {
        Some(v) => match v.parse::<u64>() {
            Ok(n) => n,
            Err(_) => return json_error(400, "invalid_since", "since must be an unsigned integer"),
        },
        None => 0,
    };
    match st.state.delta(&ns, since) {
        Ok(d) => Json(d).into_response(),
        Err(t) => (StatusCode::GONE, Json(t)).into_response(),
    }
}

async fn claim(
    State(st): State<Shared>,
    Path(ns): Path<String>,
    headers: HeaderMap,
    Json(req): Json<ClaimRequest>,
) -> Response {
    if let Err(r) = check_auth(&st, &headers) {
        return r;
    }
    if let Err(e) = st.state.boot.check_write(&ns) {
        return gate_error(e);
    }
    st.state.ensure_ns_rotated(&ns, real_now_ms());
    let results = st
        .state
        .claim(&ns, &req.owner, req.ttl_s, &req.keys, real_now_ms());
    Json(ClaimResponse { results }).into_response()
}

async fn release_claim(
    State(st): State<Shared>,
    Path(ns): Path<String>,
    headers: HeaderMap,
    Json(req): Json<ReleaseRequest>,
) -> Response {
    if let Err(r) = check_auth(&st, &headers) {
        return r;
    }
    if let Err(e) = st.state.boot.check_write(&ns) {
        return gate_error(e);
    }
    st.state.ensure_ns_rotated(&ns, real_now_ms());
    let released = st.state.release_claims(&ns, &req.owner, &req.keys);
    Json(ReleaseResponse { released }).into_response()
}

async fn epoch_info(State(st): State<Shared>, headers: HeaderMap) -> Response {
    if let Err(r) = check_auth(&st, &headers) {
        return r;
    }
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
    if let Err(r) = check_auth(&st, &headers) {
        return r;
    }
    if let Err(e) = st.state.boot.check_write(&ns) {
        return gate_error(e);
    }
    st.state.ensure_ns_rotated(&ns, real_now_ms());
    let (published, skipped) = st.state.publish(&ns, &req.owner, &req.objs, real_now_ms());
    Json(PublishResponse { published, skipped }).into_response()
}

async fn segmap(
    State(st): State<Shared>,
    Path(ns): Path<String>,
    headers: HeaderMap,
    Json(req): Json<SegMapRequest>,
) -> Response {
    if let Err(r) = check_auth(&st, &headers) {
        return r;
    }
    if let Err(e) = st.state.boot.check_read(&ns) {
        return gate_error(e);
    }
    let entries = st.state.segmap(&ns, &req.keys);
    Json(SegMapResponse { entries }).into_response()
}

async fn report(
    State(st): State<Shared>,
    Path(ns): Path<String>,
    headers: HeaderMap,
    Json(req): Json<ReportRequest>,
) -> Response {
    if let Err(r) = check_auth(&st, &headers) {
        return r;
    }
    if let Err(e) = st.state.boot.check_read(&ns) {
        return gate_error(e);
    }
    Json(st.state.report(&ns, &req, real_now_ms())).into_response()
}

async fn register(
    State(st): State<Shared>,
    Path(ns): Path<String>,
    headers: HeaderMap,
    Json(req): Json<RegisterRequest>,
) -> Response {
    if let Err(r) = check_auth(&st, &headers) {
        return r;
    }
    let desc: Descriptor = match serde_json::from_value(req.descriptor) {
        Ok(d) => d,
        Err(e) => return json_error(400, "invalid_descriptor", &e.to_string()),
    };
    if let Err(e) = st.state.boot.check_write(&ns) {
        return gate_error(e);
    }
    let resp = st.state.register(&ns, &req.instance, &desc);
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
    Json(req): Json<HeartbeatRequest>,
) -> Response {
    if let Err(r) = check_auth(&st, &headers) {
        return r;
    }
    if let Err(e) = st.state.boot.check_epoch() {
        return gate_error(e);
    }
    let ns = if req.ns.is_empty() {
        "default"
    } else {
        &req.ns
    };
    if matches!(st.state.boot.gate_for(ns), crate::boot::Gate::Loading) {
        return gate_error((503, "loading"));
    }
    let mut resp = st.state.heartbeat(&id, &req, real_now_ms());
    if matches!(
        st.state.boot.gate_for(ns),
        crate::boot::Gate::Failed | crate::boot::Gate::ReadOnly(_)
    ) {
        resp.write_enabled = false;
    }
    Json(resp).into_response()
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
    match crate::admin::bump_epoch(&st.state).await {
        Ok(epoch) => {
            let (_, generation) = st.state.epoch_info();
            Json(EpochResponse { epoch, generation }).into_response()
        }
        Err(e) => json_error(503, "persist_failed", &e),
    }
}

async fn retire(State(st): State<Shared>, Path(ns): Path<String>, headers: HeaderMap) -> Response {
    if let Err(r) = check_admin_auth(&st, &headers) {
        return r;
    }
    Json(crate::admin::retire_ns(&st.state, &ns, real_now_ms())).into_response()
}

#[cfg(test)]
#[path = "tests/api.rs"]
mod tests;
