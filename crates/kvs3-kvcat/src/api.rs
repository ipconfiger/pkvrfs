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
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use serde_json::json;
    use tower::ServiceExt;

    use crate::config::Config;

    fn app(token: Option<&str>) -> (Router, Arc<KvcatState>) {
        let mut cfg = Config {
            s3_endpoint: "http://127.0.0.1:9100".into(),
            s3_bucket: "kv".into(),
            kvcat_meta_bucket: "meta".into(),
            auth_token: token.map(|s| s.to_string()),
            ..Default::default()
        };
        cfg.parsed_features.segment_v1_unsafe = true;
        let state = Arc::new(KvcatState::new(cfg, None));
        (
            router(Arc::new(AppState {
                state: state.clone(),
            })),
            state,
        )
    }

    async fn send(
        app: &Router,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(t) = token {
            builder = builder.header("authorization", format!("Bearer {t}"));
        }
        let body = match body {
            Some(v) => {
                builder = builder.header("content-type", "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let resp = app
            .clone()
            .oneshot(builder.body(body).unwrap())
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let val = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).to_string()));
        (status, val)
    }

    #[tokio::test]
    async fn full_http_flow() {
        let (app, state) = app(None);
        let (s, v) = send(&app, "GET", "/v1/healthz", None, None).await;
        assert_eq!(s, 200);
        assert_eq!(v["status"], "ok");
        let (s, v) = send(&app, "GET", "/metrics", None, None).await;
        assert_eq!(s, 200);
        assert!(v.as_str().unwrap().contains("kvs3_kvcat_objects"));
        let (s, v) = send(&app, "GET", "/v1/ns/ns1/snapshot?format=json", None, None).await;
        assert_eq!(s, 200);
        assert_eq!(v["keys"], 0);
        // Register descriptor.
        let desc = json!({"ns_id":"ns1","fmt":1,"created_by":"i1","created_at":"t","fields":{"model_fp":"aa","hash_algo":"sha256_cbor"}});
        let (s, _) = send(
            &app,
            "POST",
            "/v1/ns/ns1/register",
            None,
            Some(json!({"instance":"i1","descriptor":desc})),
        )
        .await;
        assert_eq!(s, 200);
        // Mismatch 409.
        let bad_desc = json!({"ns_id":"ns1","fmt":1,"created_by":"i2","created_at":"t","fields":{"model_fp":"bb","hash_algo":"sha256_cbor"}});
        let (s, v) = send(
            &app,
            "POST",
            "/v1/ns/ns1/register",
            None,
            Some(json!({"instance":"i2","descriptor":bad_desc})),
        )
        .await;
        assert_eq!(s, 409);
        assert_eq!(v["status"], "mismatch");
        assert_eq!(v["fields"], json!(["model_fp"]));
        // Invalid descriptor 400.
        let (s, v) = send(
            &app,
            "POST",
            "/v1/ns/ns1/register",
            None,
            Some(json!({"instance":"i2","descriptor":{"bad":1}})),
        )
        .await;
        assert_eq!(s, 400);
        assert_eq!(v["error"], "invalid_descriptor");
        // Claim / publish / delta.
        let (s, v) = send(
            &app,
            "POST",
            "/v1/ns/ns1/claim",
            None,
            Some(json!({"owner":"i1","keys":["k1","k2"]})),
        )
        .await;
        assert_eq!(s, 200);
        assert_eq!(v["results"], json!(["granted", "granted"]));
        let objs = json!([{"key":"k1","len":4,"pos":128,"parent":"-","class":"auto","xxh3":"aa"}]);
        let (s, v) = send(
            &app,
            "POST",
            "/v1/ns/ns1/publish",
            None,
            Some(json!({"owner":"i1","objs":objs})),
        )
        .await;
        assert_eq!(s, 200);
        assert_eq!(v["published"], 1);
        assert_eq!(v["skipped"], 0);
        let (s, sv) = send(&app, "GET", "/v1/ns/ns1/snapshot?format=json", None, None).await;
        assert_eq!(s, 200);
        let seq = sv["seq"].as_u64().unwrap();
        assert!(seq >= 1_000_000);
        let (s, v) = send(
            &app,
            "GET",
            &format!("/v1/ns/ns1/delta?since={}", seq - 1),
            None,
            None,
        )
        .await;
        assert_eq!(s, 200);
        assert_eq!(v["seq"].as_u64().unwrap(), seq);
        assert_eq!(v["adds"].as_array().unwrap().len(), 1);
        let (s, _) = send(&app, "GET", "/v1/ns/ns1/delta?since=0", None, None).await;
        assert_eq!(s, 410);
        let (s, v) = send(&app, "GET", "/v1/ns/ns1/delta?since=abc", None, None).await;
        assert_eq!(s, 400);
        assert_eq!(v["error"], "invalid_since");
        // Snapshot now has key and fuse filter.
        let (s, v) = send(&app, "GET", "/v1/ns/ns1/snapshot?format=json", None, None).await;
        assert_eq!(s, 200);
        assert_eq!(v["keys"], 1);
        assert_eq!(v["filter"]["kind"], "fuse16");
        // Report frontier and absent.
        let rep = json!({"instance":"i1","applied_seq":seq,"access":["k1"],"absent":[],"corrupt":[],"frontier":[{"key":"f","req":"r1"}]});
        let (s, v) = send(&app, "POST", "/v1/ns/ns1/report", None, Some(rep)).await;
        assert_eq!(s, 200);
        assert_eq!(v["frontier_counts"][0]["count"], 1);
        // Heartbeat + flags + epoch bump.
        let hb = json!({"ns":"ns1","epoch":null,"read_demand_bytes_per_s":1000.0,"write_demand_bytes_per_s":100.0});
        let (s, v) = send(&app, "POST", "/v1/instances/i1/heartbeat", None, Some(hb)).await;
        assert_eq!(s, 200);
        assert_eq!(v["share_ttl_s"], 5);
        assert!(v["read_grant_bytes_per_s"].as_f64().unwrap() >= 0.0);
        let (s, v) = send(
            &app,
            "POST",
            "/v1/admin/instances/i1/flags",
            None,
            Some(json!({"read_enabled":false})),
        )
        .await;
        assert_eq!(s, 200);
        assert_eq!(v["read_enabled"], false);
        let (s, _) = send(
            &app,
            "POST",
            "/v1/admin/instances/nope/flags",
            None,
            Some(json!({"read_enabled":false})),
        )
        .await;
        assert_eq!(s, 404);
        let (s, v) = send(&app, "POST", "/v1/admin/epoch/bump", None, None).await;
        assert_eq!(s, 200);
        assert_eq!(v["epoch"], 1);
        let (s, v) = send(&app, "POST", "/v1/admin/ns/ns1/retire", None, None).await;
        assert_eq!(s, 200);
        assert_eq!(v["tombstoned"], 1);
        // Delta 410 path after log eviction.
        {
            let mut map = state.namespaces.write().unwrap();
            let ns = map.get_mut("ns1").unwrap();
            for i in 0..8100 {
                ns.append_delta(vec![], vec![format!("x{i}")]);
            }
        }
        let (s, v) = send(&app, "GET", "/v1/ns/ns1/delta?since=0", None, None).await;
        assert_eq!(s, 410);
        assert_eq!(v["error"], "too_far_behind");
    }

    #[tokio::test]
    async fn segmap_returns_only_present_segment_entries_in_request_order() {
        let (app, state) = app(None);
        let objs = json!([
            {"key":"k1","len":4,"pos":1,"parent":"-","class":"auto","xxh3":"aa","durability":"temp","seg":"seg/ns1/aa/bb/100-inst-job-0.seg","seg_off":0,"mac":"m1"},
            {"key":"k2","len":4,"pos":1,"parent":"-","class":"auto","xxh3":"bb"},
            {"key":"k4","len":8,"pos":1,"parent":"-","class":"auto","xxh3":"cc","seg":"seg/ns1/aa/bb/100-inst-job-0.seg","seg_off":128,"mac":"m4"}
        ]);
        let (s, _) = send(
            &app,
            "POST",
            "/v1/ns/ns1/publish",
            None,
            Some(json!({"owner":"i","objs":objs})),
        )
        .await;
        assert_eq!(s, 200);
        let (s, v) = send(
            &app,
            "POST",
            "/v1/ns/ns1/segmap",
            None,
            Some(json!({"keys":["k1","missing","k2","k4"]})),
        )
        .await;
        assert_eq!(s, 200);
        let entries = v["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["key"], "k1");
        assert_eq!(entries[0]["seg"], "seg/ns1/aa/bb/100-inst-job-0.seg");
        assert_eq!(entries[0]["seg_off"], 0);
        assert_eq!(entries[0]["mac"], "m1");
        assert_eq!(entries[0]["durability"], "temp");
        assert_eq!(entries[1]["key"], "k4");
        assert_eq!(entries[1]["seg_off"], 128);
        // Durable entry serializes empty durability (empty => durable).
        assert_eq!(entries[1]["durability"], "");
        // Tombstoned chunk is no longer returned.
        state
            .namespaces
            .write()
            .unwrap()
            .get_mut("ns1")
            .unwrap()
            .tombstone("k1", 1000);
        let (s, v) = send(
            &app,
            "POST",
            "/v1/ns/ns1/segmap",
            None,
            Some(json!({"keys":["k1","k4"]})),
        )
        .await;
        assert_eq!(s, 200);
        let entries = v["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["key"], "k4");
        // Unknown namespace returns an empty entries array.
        let (s, v) = send(
            &app,
            "POST",
            "/v1/ns/nope/segmap",
            None,
            Some(json!({"keys":["k1"]})),
        )
        .await;
        assert_eq!(s, 200);
        assert_eq!(v["entries"], json!([]));
        // Auth uses the same data token as claim/report.
        let (app_t, _) = self::app(Some("secret"));
        let (s, _) = send(
            &app_t,
            "POST",
            "/v1/ns/ns1/segmap",
            None,
            Some(json!({"keys":["k1"]})),
        )
        .await;
        assert_eq!(s, 401);
        let (s, _) = send(
            &app_t,
            "POST",
            "/v1/ns/ns1/segmap",
            Some("secret"),
            Some(json!({"keys":["k1"]})),
        )
        .await;
        assert_eq!(s, 200);
    }

    #[tokio::test]
    async fn http_metrics_readyz_and_gates() {
        let (app, state) = app(Some("tok"));
        let (s, _) = send(&app, "GET", "/v1/healthz", None, None).await;
        assert_eq!(s, 200);
        let (s, _) = send(&app, "GET", "/v1/ns/ns1/snapshot", None, None).await;
        assert_eq!(s, 401);
        let (s, _) = send(&app, "GET", "/v1/ns/ns1/snapshot", Some("tok"), None).await;
        assert_eq!(s, 200);
        let (s, _) = send(&app, "GET", "/v1/no-such-route", Some("tok"), None).await;
        assert_eq!(s, 404);
        let text = state.prometheus_metrics();
        assert!(
            text.contains("kvs3_kvcat_http_requests_total{route=\"/v1/healthz\",status=\"200\"} 1")
        );
        assert!(text.contains(
            "kvs3_kvcat_http_requests_total{route=\"/v1/ns/{ns}/snapshot\",status=\"401\"} 1"
        ));
        assert!(text.contains("kvs3_kvcat_http_requests_total{route=\"other\",status=\"404\"} 1"));
        assert!(text.contains("kvs3_kvcat_http_request_seconds_bucket"));

        // readyz is open and ready by default.
        let (s, v) = send(&app, "GET", "/v1/readyz", None, None).await;
        assert_eq!(s, 200);
        assert_eq!(v["ready"], true);

        // One failed namespace is degraded (200), not global unready.
        state.boot.put_ns(
            "ns1",
            crate::boot::NsLoad {
                gate: crate::boot::Gate::Failed,
                truncated: None,
                attempts: 1,
                next_at_ms: 0,
                first_at_ms: real_now_ms(),
            },
            None,
        );
        state.boot.put_ns(
            "ns2",
            crate::boot::NsLoad {
                gate: crate::boot::Gate::Ready,
                truncated: None,
                attempts: 1,
                next_at_ms: 0,
                first_at_ms: real_now_ms(),
            },
            None,
        );
        let (s, v) = send(&app, "GET", "/v1/readyz", None, None).await;
        assert_eq!(s, 200);
        assert!(v["degraded"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x == "ns_failed:ns1"));
        let (s, _) = send(&app, "GET", "/v1/ns/ns1/snapshot", Some("tok"), None).await;
        assert_eq!(s, 503);
        let (s, _) = send(&app, "GET", "/v1/ns/ns2/snapshot", Some("tok"), None).await;
        assert_eq!(s, 200);

        // epoch_ready gating.
        state.boot.set_epoch_ready(false);
        let (s, _) = send(&app, "GET", "/v1/epoch", Some("tok"), None).await;
        assert_eq!(s, 503);
    }

    #[tokio::test]
    async fn auth_token_enforced() {
        let (app, _) = app(Some("secret"));
        let (s, v) = send(&app, "GET", "/v1/ns/n/snapshot", None, None).await;
        assert_eq!(s, 401);
        assert_eq!(v["error"], "unauthorized");
        let (s, _) = send(&app, "GET", "/v1/ns/n/snapshot", Some("wrong"), None).await;
        assert_eq!(s, 401);
        let (s, _) = send(&app, "GET", "/v1/ns/n/snapshot", Some("secret"), None).await;
        assert_eq!(s, 200);
        // healthz and metrics stay open.
        assert_eq!(send(&app, "GET", "/v1/healthz", None, None).await.0, 200);
    }
    #[tokio::test]
    async fn admin_token_required_and_separate_from_data_token() {
        let cfg = Config {
            s3_endpoint: "http://127.0.0.1:9100".into(),
            s3_bucket: "kv".into(),
            kvcat_meta_bucket: "meta".into(),
            auth_token: Some("data".into()),
            admin_token: Some("admin".into()),
            ..Default::default()
        };
        cfg.validate().unwrap();
        let state = Arc::new(KvcatState::new(cfg, None));
        let app = router(Arc::new(AppState { state }));
        // Admin endpoints reject the data token.
        let (s, _) = send(&app, "POST", "/v1/admin/epoch/bump", Some("data"), None).await;
        assert_eq!(s, 401);
        let (s, _) = send(&app, "POST", "/v1/admin/ns/x/retire", Some("data"), None).await;
        assert_eq!(s, 401);
        let (s, _) = send(
            &app,
            "POST",
            "/v1/admin/instances/x/flags",
            Some("data"),
            Some(json!({"read_enabled":true})),
        )
        .await;
        assert_eq!(s, 401);
        // Admin token works on admin endpoints.
        let (s, v) = send(&app, "POST", "/v1/admin/epoch/bump", Some("admin"), None).await;
        assert_eq!(s, 200);
        assert_eq!(v["epoch"], 1);
        // Data endpoints accept data token and reject admin token.
        let (s, _) = send(&app, "GET", "/v1/epoch", Some("data"), None).await;
        assert_eq!(s, 200);
        let (s, _) = send(&app, "GET", "/v1/epoch", Some("admin"), None).await;
        assert_eq!(s, 401);
    }

    async fn send_raw(
        app: &Router,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (u16, String, Vec<u8>) {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(t) = token {
            builder = builder.header("authorization", format!("Bearer {t}"));
        }
        let body = match body {
            Some(v) => {
                builder = builder.header("content-type", "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let resp = app
            .clone()
            .oneshot(builder.body(body).unwrap())
            .await
            .unwrap();
        let status = resp.status().as_u16();
        let ct = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, ct, bytes.to_vec())
    }

    #[tokio::test]
    async fn snapshot_binary_default_json_compat_and_cache() {
        let (app, _state) = app(None);
        let (s, _) = send(
            &app,
            "POST",
            "/v1/ns/ns1/claim",
            None,
            Some(json!({"owner":"i","keys":["k1"]})),
        )
        .await;
        assert_eq!(s, 200);
        let objs = json!([{"key":"k1","len":4,"pos":1,"parent":"-","class":"auto","xxh3":"aa"}]);
        let (s, _) = send(
            &app,
            "POST",
            "/v1/ns/ns1/publish",
            None,
            Some(json!({"owner":"i","objs":objs})),
        )
        .await;
        assert_eq!(s, 200);
        let (s, ct, bytes) = send_raw(&app, "GET", "/v1/ns/ns1/snapshot", None, None).await;
        assert_eq!(s, 200);
        assert_eq!(ct, "application/octet-stream");
        assert!(bytes.starts_with(b"KVS3SNP2"));
        let d = kvs3_common::snapfmt::decode_snapshot_bytes(&bytes).unwrap();
        assert_eq!(d.ns, "ns1");
        assert!(d.seq >= 1_000_000);
        assert_eq!(d.keys, 1);
        let first_seq = d.seq;
        // Same seq returns the cached Arc content unchanged.
        let (_, _, bytes2) = send_raw(&app, "GET", "/v1/ns/ns1/snapshot", None, None).await;
        assert_eq!(bytes, bytes2);
        // JSON compatibility via ?format=json.
        let (s, v) = send(&app, "GET", "/v1/ns/ns1/snapshot?format=json", None, None).await;
        assert_eq!(s, 200);
        assert_eq!(v["keys"], 1);
        assert_eq!(v["seq"].as_u64().unwrap(), first_seq);
        // New seq invalidates and returns a rebuilt snapshot.
        let (s, _) = send(
            &app,
            "POST",
            "/v1/ns/ns1/publish",
            None,
            Some(json!({"owner":"i","objs":[{"key":"k2","len":4,"pos":1,"parent":"-","class":"auto","xxh3":"bb"}]})),
        )
        .await;
        assert_eq!(s, 200);
        let (_, _, bytes3) = send_raw(&app, "GET", "/v1/ns/ns1/snapshot", None, None).await;
        let d3 = kvs3_common::snapfmt::decode_snapshot_bytes(&bytes3).unwrap();
        assert_eq!(d3.seq, first_seq + 1);
        assert_eq!(d3.keys, 2);
    }
}
