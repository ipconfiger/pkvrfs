use super::*;
use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use serde_json::json;
use tower::ServiceExt;

use crate::config::Config;

fn k(name: &str) -> String {
    let mut h = [0u8; 32];
    for (i, b) in name.bytes().enumerate() {
        h[i % 32] = h[i % 32]
            .wrapping_add(b)
            .wrapping_add((i as u8).wrapping_mul(17));
    }
    h[0] = h[0].wrapping_add(name.len() as u8);
    kvs3_common::key::key_id(&h, 0).unwrap()
}

fn app(token: Option<&str>) -> (Router, Arc<KvcatState>) {
    let mut cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        auth_token: token.map(|s| s.to_string()),
        ..Default::default()
    };
    cfg.parsed_features.segment_v1_unsafe = true;
    cfg.parsed_features.lease = "off".into();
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
        Some(json!({"owner":"i1","keys":[k("k1"),k("k2")]})),
    )
    .await;
    assert_eq!(s, 200);
    assert_eq!(v["results"], json!(["granted", "granted"]));
    let objs = json!([{"key":k("k1"),"len":4,"pos":128,"parent":"-","class":"auto","xxh3":"aa"}]);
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
    let rep = json!({"instance":"i1","applied_seq":seq,"access":[k("k1")],"absent":[],"corrupt":[],"frontier":[{"key":"f","req":"r1"}]});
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
        {"key":k("k1"),"len":4,"pos":1,"parent":"-","class":"auto","xxh3":"aa","durability":"temp","seg":"seg/ns1/aa/bb/100-inst-job-0.seg","seg_off":0,"mac":"m1"},
        {"key":k("k2"),"len":4,"pos":1,"parent":"-","class":"auto","xxh3":"bb"},
        {"key":k("k4"),"len":8,"pos":1,"parent":"-","class":"auto","xxh3":"cc","seg":"seg/ns1/aa/bb/100-inst-job-0.seg","seg_off":128,"mac":"m4"}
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
        Some(json!({"keys":[k("k1"),k("missing"),k("k2"),k("k4")]})),
    )
    .await;
    assert_eq!(s, 200);
    let entries = v["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["key"], k("k1"));
    assert_eq!(entries[0]["seg"], "seg/ns1/aa/bb/100-inst-job-0.seg");
    assert_eq!(entries[0]["seg_off"], 0);
    assert_eq!(entries[0]["mac"], "m1");
    assert_eq!(entries[0]["durability"], "temp");
    assert_eq!(entries[1]["key"], k("k4"));
    assert_eq!(entries[1]["seg_off"], 128);
    // Durable entry serializes empty durability (empty => durable).
    assert_eq!(entries[1]["durability"], "");
    // Tombstoned chunk is no longer returned.
    let k1 = k("k1");
    state
        .namespaces
        .write()
        .unwrap()
        .get_mut("ns1")
        .unwrap()
        .tombstone(&k1, 1000);
    let (s, v) = send(
        &app,
        "POST",
        "/v1/ns/ns1/segmap",
        None,
        Some(json!({"keys":[k("k1"),k("k4")]})),
    )
    .await;
    assert_eq!(s, 200);
    let entries = v["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["key"], k("k4"));
    // Unknown namespace returns an empty entries array.
    let (s, v) = send(
        &app,
        "POST",
        "/v1/ns/nope/segmap",
        None,
        Some(json!({"keys":[k("k1")]})),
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
        Some(json!({"keys":[k("k1")]})),
    )
    .await;
    assert_eq!(s, 401);
    let (s, _) = send(
        &app_t,
        "POST",
        "/v1/ns/ns1/segmap",
        Some("secret"),
        Some(json!({"keys":[k("k1")]})),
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
    assert!(text.contains("kvs3_kvcat_http_requests_total{route=\"/v1/healthz\",status=\"200\"} 1"));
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
        Some(json!({"owner":"i","keys":[k("k1")]})),
    )
    .await;
    assert_eq!(s, 200);
    let objs = json!([{"key":k("k1"),"len":4,"pos":1,"parent":"-","class":"auto","xxh3":"aa"}]);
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
            Some(json!({"owner":"i","objs":[{"key":k("k2"),"len":4,"pos":1,"parent":"-","class":"auto","xxh3":"bb"}]})),
        )
        .await;
    assert_eq!(s, 200);
    let (_, _, bytes3) = send_raw(&app, "GET", "/v1/ns/ns1/snapshot", None, None).await;
    let d3 = kvs3_common::snapfmt::decode_snapshot_bytes(&bytes3).unwrap();
    assert_eq!(d3.seq, first_seq + 1);
    assert_eq!(d3.keys, 2);
}

#[tokio::test]
async fn dp07_dp11_wire_fields_and_long_poll() {
    let (app, _state) = app(None);
    // Heartbeat with new §3.4 fields returns offers/permits/timeline.
    let hb = json!({
        "ns":"ns1","boot_id":"b1","hb_seq":1,
        "read_demand_bytes_per_s":1000.0,
        "read_backlog_bytes": 4096,
        "get_permits_held": 0, "get_permits_cap": 8,
        "put_permits_held": 0, "put_permits_cap": 4
    });
    let (s, v) = send(&app, "POST", "/v1/instances/i1/heartbeat", None, Some(hb)).await;
    assert_eq!(s, 200);
    assert!(v["read_offer_bytes_per_s"].as_f64().unwrap() > 0.0);
    assert_eq!(v["read_readers"], 1);
    assert!(v["get_permits"].is_u64());
    let gp = v["get_permits"].as_u64().unwrap();
    assert!((1..=8).contains(&gp));
    assert!(v["timeline"].is_u64());
    // Claim with boot_id/est_ms, publish response carries seq/timeline.
    let (s, v) = send(
        &app,
        "POST",
        "/v1/ns/ns1/claim",
        None,
        Some(json!({"owner":"i1","boot_id":"b1","ttl_s":9999,"est_ms":5000,"keys":[k("aa"),k("bb")]})),
    )
    .await;
    assert_eq!(s, 200);
    assert_eq!(v["results"], json!(["granted", "granted"]));
    let (_, sv) = send(&app, "GET", "/v1/ns/ns1/snapshot?format=json", None, None).await;
    let base_seq = sv["seq"].as_u64().unwrap();
    let (s, v) = send(
        &app,
        "GET",
        &format!("/v1/ns/ns1/delta?since={base_seq}&instance=i2"),
        None,
        None,
    )
    .await;
    assert_eq!(s, 200);
    assert!(v["timeline"].is_u64());
    let tent = v["tentative"].as_array().unwrap();
    assert_eq!(tent.len(), 1);
    assert_eq!(tent[0]["key"], k("aa"));
    assert_eq!(tent[0]["rows"], 2);
    assert_eq!(tent[0]["owner16"].as_str().unwrap().len(), 16);
    assert!(tent[0]["eta_ms"].as_u64().unwrap() > 0);
    // Long poll wakes up on publish.
    let app2 = app.clone();
    let waiter = tokio::spawn(async move {
        let (s, v) = send(
            &app2,
            "GET",
            &format!("/v1/ns/ns1/delta?since={base_seq}&instance=i3&wait_ms=500"),
            None,
            None,
        )
        .await;
        (s, v)
    });
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    let (s, v) = send(
        &app,
        "POST",
        "/v1/ns/ns1/publish",
        None,
        Some(json!({"owner":"i1","objs":[{"key":k("aa"),"len":4,"pos":1,"parent":"-","class":"auto","xxh3":"aa"}]})),
    )
    .await;
    assert_eq!(s, 200);
    assert!(v["seq"].as_u64().unwrap() > 0);
    assert!(v["timeline"].is_u64());
    let (s, v) = waiter.await.unwrap();
    assert_eq!(s, 200);
    assert_eq!(v["adds"].as_array().unwrap().len(), 1);
    // invalid wait_ms is clamped, not rejected; timeline mismatch 410.
    let (s, v) = send(
        &app,
        "GET",
        &format!("/v1/ns/ns1/delta?since={base_seq}&timeline=99"),
        None,
        None,
    )
    .await;
    assert_eq!(s, 410);
    assert_eq!(v["error"], "timeline_changed");
}

#[tokio::test]
async fn strict_ns_and_admin_rules_and_instances() {
    let mut cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    cfg.parsed_features.strict_ns = true;
    let state = Arc::new(KvcatState::new(cfg, None));
    let app = router(Arc::new(AppState { state }));
    let (s, v) = send(
        &app,
        "GET",
        "/v1/ns/unknown/snapshot?format=json",
        None,
        None,
    )
    .await;
    assert_eq!(s, 404);
    assert_eq!(v["error"], "unknown_ns");
    // Rules PUT/GET and instances list.
    let body = json!({"expect_rev":0,"rules":[{"id":"iso","match":{"instance":"i*"},"read":true,"write":false}]});
    let (s, v) = send(&app, "PUT", "/v1/admin/rules", None, Some(body)).await;
    assert_eq!(s, 200);
    assert_eq!(v["rev"], 1);
    let (s, v) = send(&app, "GET", "/v1/admin/rules", None, None).await;
    assert_eq!(s, 200);
    assert_eq!(v["rev"], 1);
    assert_eq!(v["rules"][0]["id"], "iso");
    // Stale expect_rev conflicts.
    let (s, _) = send(
        &app,
        "PUT",
        "/v1/admin/rules",
        None,
        Some(json!({"expect_rev":0,"rules":[]})),
    )
    .await;
    assert_eq!(s, 409);
    let hb = json!({"ns":"ns1","read_demand_bytes_per_s":1.0});
    let (s, _) = send(&app, "POST", "/v1/instances/i1/heartbeat", None, Some(hb)).await;
    assert_eq!(s, 200);
    let (s, v) = send(&app, "GET", "/v1/admin/instances", None, None).await;
    assert_eq!(s, 200);
    assert_eq!(v["instances"][0]["instance_id"], "i1");
    // Rule applies on heartbeat (write disabled, read enabled).
    let (_, v) = send(
        &app,
        "POST",
        "/v1/instances/i1/heartbeat",
        None,
        Some(json!({"ns":"ns1"})),
    )
    .await;
    assert_eq!(v["write_enabled"], false);
    assert_eq!(v["read_enabled"], true);
}

async fn send_headers(
    app: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (u16, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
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
async fn c120_instance_token_identity_binding_and_require_mode() {
    let key = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let mut cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        auth_token: Some("shared-token-0123456789".into()),
        admin_token: Some("admin-token-0123456789".into()),
        fleet_key: Some(key.into()),
        ..Default::default()
    };
    cfg.parsed_features.instance_tokens = "require".into();
    let state = Arc::new(KvcatState::new(cfg, None));
    let app = router(Arc::new(AppState {
        state: state.clone(),
    }));
    let tok_a = crate::secret::instance_token(key.as_bytes(), "instA");
    let auth = format!("Bearer {tok_a}");
    let h = [
        ("authorization", auth.as_str()),
        ("x-kvs3-instance", "instA"),
    ];
    // Principal::Instance(instA) acting as instB -> 403 identity_mismatch.
    let (s, v) = send_headers(
        &app,
        "POST",
        "/v1/ns/ns1/claim",
        &h,
        Some(json!({"owner":"instB","keys":[k("k1")]})),
    )
    .await;
    assert_eq!(s, 403);
    assert_eq!(v["error"], "identity_mismatch");
    // Matching identity is accepted.
    let (s, _) = send_headers(
        &app,
        "POST",
        "/v1/ns/ns1/claim",
        &h,
        Some(json!({"owner":"instA","keys":[k("k1")]})),
    )
    .await;
    assert_eq!(s, 200);
    // Shared token is rejected in require mode.
    let shared = "Bearer shared-token-0123456789";
    let (s, _) = send_headers(
        &app,
        "POST",
        "/v1/ns/ns1/claim",
        &[("authorization", shared)],
        Some(json!({"owner":"instA","keys":[k("k1")]})),
    )
    .await;
    assert_eq!(s, 401);
    // Delta query instance identity is also enforced.
    let (s, v) = send_headers(
        &app,
        "GET",
        "/v1/ns/ns1/delta?since=0&instance=instB",
        &h,
        None,
    )
    .await;
    assert_eq!(s, 403);
    assert_eq!(v["error"], "identity_mismatch");
}

#[tokio::test]
async fn c121_duplicate_instance_409_and_authority_fields() {
    let (app, state) = app(None);
    let desc = json!({"ns_id":"ns1","fmt":1,"created_by":"i1","created_at":"t","fields":{"model_fp":"aa","hash_algo":"sha256_cbor"}});
    let (s, _) = send(
        &app,
        "POST",
        "/v1/ns/ns1/register",
        None,
        Some(json!({"instance":"i1","boot_id":"boot-a","descriptor":desc})),
    )
    .await;
    assert_eq!(s, 200);
    let (s, v) = send(
        &app,
        "POST",
        "/v1/ns/ns1/register",
        None,
        Some(json!({"instance":"i1","boot_id":"boot-b","descriptor":desc})),
    )
    .await;
    assert_eq!(s, 409);
    assert_eq!(v["error"], "duplicate_instance");
    // Heartbeat: first boots the instance, second boot within 5 s -> 409.
    let (s, _) = send(
        &app,
        "POST",
        "/v1/instances/i2/heartbeat",
        None,
        Some(json!({"ns":"ns1","boot_id":"hboot-a"})),
    )
    .await;
    assert_eq!(s, 200);
    let (s, v) = send(
        &app,
        "POST",
        "/v1/instances/i2/heartbeat",
        None,
        Some(json!({"ns":"ns1","boot_id":"hboot-b"})),
    )
    .await;
    assert_eq!(s, 409);
    assert_eq!(v["error"], "duplicate_instance");
    // Authority reflects configured state_format and row_bytes.
    let mut cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    cfg.parsed_features.state_format = "v2".into();
    let st2 = KvcatState::new(cfg, None);
    let d = kvs3_common::ns::Descriptor::new("n", "i", "t", json!({"model_fp":"a"})).unwrap();
    let req = RegisterRequest {
        instance: "i".into(),
        descriptor: json!({}),
        caps: vec![],
        build_id: "b".into(),
        boot_id: "boot".into(),
        row_bytes: 256,
        deadline_cap_ms: 0,
        timeline: 0,
    };
    let resp = st2.register_with("n", &req, &d);
    let auth = resp.authority.unwrap();
    assert_eq!(auth.row_bytes, 256);
    assert_eq!(auth.state_format, "v2");
    let _ = state;
}

#[tokio::test]
async fn c139_timeline_stale_delta_410_and_register_fork_seq() {
    let (app, state) = app(None);
    state.ensure_ns("ns1");
    state.timeline.store(7, Ordering::Relaxed);
    state.record_timeline(5, 10);
    state.record_timeline(7, 30);
    {
        let mut map = state.namespaces.write().unwrap();
        map.get_mut("ns1").unwrap().seq = 100;
    }
    // Old timeline since > safe_seq -> 410 timeline_changed.
    let (s, v) = send(
        &app,
        "GET",
        "/v1/ns/ns1/delta?since=31&timeline=5",
        None,
        None,
    )
    .await;
    assert_eq!(s, 410);
    assert_eq!(v["error"], "timeline_changed");
    assert!(v.get("oldest_seq").is_some());
    // Stale timeline older than retained history -> 410.
    let (s, v) = send(
        &app,
        "GET",
        "/v1/ns/ns1/delta?since=5&timeline=1",
        None,
        None,
    )
    .await;
    assert_eq!(s, 410);
    assert_eq!(v["error"], "timeline_changed");
    // Prefix timeline within safe_seq -> 200 with current timeline.
    let (s, v) = send(
        &app,
        "GET",
        "/v1/ns/ns1/delta?since=5&timeline=5",
        None,
        None,
    )
    .await;
    assert_eq!(s, 200);
    assert_eq!(v["timeline"], 7);
    // register uses req.timeline for fork_seq.
    let d = kvs3_common::ns::Descriptor::new("n", "i", "t", json!({"model_fp":"a"})).unwrap();
    let req = RegisterRequest {
        instance: "i".into(),
        descriptor: json!({}),
        caps: vec![],
        build_id: "b".into(),
        boot_id: "b".into(),
        row_bytes: 0,
        deadline_cap_ms: 0,
        timeline: 5,
    };
    let resp = state.register_with("n", &req, &d);
    assert_eq!(resp.timeline, 7);
    assert_eq!(resp.fork_seq, 30);
}

#[tokio::test]
async fn c264_admin_routes_exist_with_honest_behavior() {
    let fp = "ab".repeat(32);
    let mut cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        auth_token: Some("tok-0123456789abcdef".into()),
        admin_token: Some("adm-0123456789abcdef".into()),
        ..Default::default()
    };
    cfg.parsed_features.instance_tokens = "off".into();
    let st = Arc::new(KvcatState::new(cfg, None));
    let app2 = router(Arc::new(AppState { state: st.clone() }));
    let d = kvs3_common::ns::Descriptor::new("ns1", "i", "t", json!({"model_fp":"a"})).unwrap();
    let req = RegisterRequest {
        instance: "i".into(),
        descriptor: json!({}),
        caps: vec![],
        build_id: "b".into(),
        boot_id: "b".into(),
        row_bytes: 0,
        deadline_cap_ms: 0,
        timeline: 0,
    };
    st.register_with("ns1", &req, &d);
    let (s, v) = send(
        &app2,
        "POST",
        "/v1/admin/none_hash/reset",
        Some("adm-0123456789abcdef"),
        Some(json!({"ns":"ns1","none_hash_fp": fp})),
    )
    .await;
    assert_eq!(s, 200);
    assert_eq!(v["new"], fp);
    // rollback route is wired (invalid body is 400, unknown generation 404/503).
    let (s, v) = send(
        &app2,
        "POST",
        "/v1/admin/ns/ns1/rollback",
        Some("adm-0123456789abcdef"),
        Some(json!({})),
    )
    .await;
    assert_eq!(s, 400);
    assert_eq!(v["error"], "invalid_generation");
    let (s, v) = send(
        &app2,
        "POST",
        "/v1/admin/ns/ns1/rollback",
        Some("adm-0123456789abcdef"),
        Some(json!({"generation": 99})),
    )
    .await;
    assert_eq!(s, 503);
    assert!(v.get("error").is_some());
}

async fn get_raw(app: &Router, uri: &str) -> (u16, axum::http::HeaderMap, Vec<u8>) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, headers, bytes.to_vec())
}

#[tokio::test]
async fn c073_bf16_filter_api_is_negotiated_and_cached() {
    let mut cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    cfg.parsed_features.segment_v1_unsafe = true;
    cfg.parsed_features.filter_bf16 = true;
    let state = Arc::new(KvcatState::new(cfg, None));
    let h = vec![9u8; 32];
    let kid = kvs3_common::key::key_id(&h, 0).unwrap();
    let meta = kvs3_common::proto::ObjMeta {
        key: kid,
        len: 4,
        pos: 0,
        parent: "-".into(),
        class: "auto".into(),
        xxh3: "aa".into(),
        durability: String::new(),
        seg: String::new(),
        seg_off: 0,
        mac: String::new(),
    };
    state.publish("n", "i", std::slice::from_ref(&meta), 100);
    let app_bf16 = router(Arc::new(AppState {
        state: state.clone(),
    }));
    let (s, _, b1) = get_raw(&app_bf16, "/v1/ns/n/snapshot?filter=bf16").await;
    assert_eq!(s, 200);
    assert_eq!(&b1[..8], b"KVS3SNP2");
    assert_eq!(b1[8], 0b11, "bf16 format flags");
    let crc = u32::from_le_bytes(b1[b1.len() - 4..].try_into().unwrap());
    assert_eq!(crc, crc32fast::hash(&b1[..b1.len() - 4]));
    let (s, _, b2) = get_raw(&app_bf16, "/v1/ns/n/snapshot?filter=bf16").await;
    assert_eq!(s, 200);
    assert_eq!(b1, b2);
    // Without the filter the legacy fuse16 response is unchanged.
    let (s, _, legacy) = get_raw(&app_bf16, "/v1/ns/n/snapshot").await;
    assert_eq!(s, 200);
    assert_eq!(legacy[8], 1);
    let decoded = kvs3_common::snapfmt::decode_snapshot_bytes(&legacy).unwrap();
    assert_eq!(decoded.filter.as_ref().unwrap().kind(), "fuse16");
}

#[tokio::test]
async fn c097_strict_ns_all_routes_and_read_no_create_and_cap() {
    let mut cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    cfg.parsed_features.strict_ns = true;
    let state = Arc::new(KvcatState::new(cfg, None));
    let app_strict = router(Arc::new(AppState {
        state: state.clone(),
    }));
    for (method, uri, body) in [
        ("GET", "/v1/ns/unknown/snapshot?format=json", None),
        ("GET", "/v1/ns/unknown/delta?since=0", None),
        (
            "POST",
            "/v1/ns/unknown/claim",
            Some(json!({"owner":"i","keys":["k"]})),
        ),
        (
            "POST",
            "/v1/ns/unknown/claim/release",
            Some(json!({"owner":"i","keys":["k"]})),
        ),
        (
            "POST",
            "/v1/ns/unknown/publish",
            Some(json!({"owner":"i","objs":[]})),
        ),
        (
            "POST",
            "/v1/ns/unknown/report",
            Some(json!({"instance":"i"})),
        ),
        ("POST", "/v1/ns/unknown/segmap", Some(json!({"keys":[]}))),
    ] {
        let (s, v) = send(&app_strict, method, uri, None, body).await;
        assert_eq!(s, 404, "{method} {uri}: {v}");
        assert_eq!(v["error"], "unknown_ns");
    }
    assert!(state.namespaces.read().unwrap().is_empty());

    // strict_ns=false: read routes still never create namespaces.
    let (app2, state2) = app(None);
    for i in 0..300 {
        let (s, _) = send(
            &app2,
            "GET",
            &format!("/v1/ns/read{i}/snapshot?format=json"),
            None,
            None,
        )
        .await;
        assert_eq!(s, 200);
        let (s, _) = send(
            &app2,
            "GET",
            &format!("/v1/ns/read{i}/delta?since=0"),
            None,
            None,
        )
        .await;
        assert_eq!(s, 200);
    }
    assert_eq!(state2.namespaces.read().unwrap().len(), 0);
    // Write routes create unknown namespaces but the 256 cap holds (409).
    for i in 0..260 {
        let (s, v) = send(
            &app2,
            "POST",
            &format!("/v1/ns/write{i}/publish"),
            None,
            Some(json!({"owner":"i","objs":[]})),
        )
        .await;
        if i < 256 {
            assert_eq!(s, 200, "i={i}: {v}");
        } else {
            assert_eq!(s, 409, "i={i}: {v}");
            assert_eq!(v["error"], "ns_limit");
        }
    }
    assert_eq!(state2.namespaces.read().unwrap().len(), 256);
}

#[tokio::test]
async fn c074_canonical_key_and_meta_validation_both_modes() {
    let build = |strict: bool| {
        let mut cfg = Config {
            s3_endpoint: "http://127.0.0.1:9100".into(),
            s3_bucket: "kv".into(),
            kvcat_meta_bucket: "meta".into(),
            ..Default::default()
        };
        cfg.parsed_features.strict_parse = strict;
        cfg.parsed_features.lease = "off".into();
        let state = Arc::new(KvcatState::new(cfg, None));
        let app = router(Arc::new(AppState {
            state: state.clone(),
        }));
        (app, state)
    };
    let short = "ab-g1".to_string();
    let upper = format!("{}-g1", "AB".repeat(32));
    let lead = format!("{}-g01", "ab".repeat(32));
    let canonical = k("valid");

    // Non-strict: malformed keys and invalid metadata elements are skipped
    // and counted, and never enter the directory.
    let (app, state) = build(false);
    let objs = json!([
        {"key":"foo","len":4294967295u32,"pos":0,"parent":"-","class":"auto","xxh3":"aa"},
        {"key":short,"len":4,"pos":0,"parent":"-","class":"auto","xxh3":"aa"},
        {"key":upper,"len":4,"pos":0,"parent":"-","class":"auto","xxh3":"aa"},
        {"key":lead,"len":4,"pos":0,"parent":"-","class":"auto","xxh3":"aa"},
        {"key":canonical,"len":4,"pos":0,"parent":"-","class":"bogus","xxh3":"aa"},
        {"key":canonical,"len":4,"pos":0,"parent":"-","class":"auto","durability":"weird","xxh3":"aa"},
        {"key":canonical,"len":4,"pos":0,"parent":"-","class":"auto","xxh3":"aa","seg":"seg/x","seg_off":0,"mac":"m"}
    ]);
    let (s, v) = send(
        &app,
        "POST",
        "/v1/ns/ns1/publish",
        None,
        Some(json!({"owner":"i","objs":objs})),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["published"], 0);
    assert_eq!(v["skipped"], 7);
    {
        let map = state.namespaces.read().unwrap();
        assert_eq!(map["ns1"].present_count(), 0);
        assert!(map["ns1"].objs.is_empty());
    }
    assert!(
        state
            .metrics
            .strict_would_reject_counts
            .lock()
            .unwrap()
            .get("/v1/ns/{ns}/publish")
            .copied()
            .unwrap_or(0)
            >= 7
    );
    let (s, v) = send(
        &app,
        "POST",
        "/v1/ns/ns1/claim",
        None,
        Some(json!({"owner":"i","keys":["foo", short.clone(), upper.clone(), lead.clone()]})),
    )
    .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        v["results"],
        json!(["skipped", "skipped", "skipped", "skipped"])
    );
    assert!(
        state
            .metrics
            .strict_would_reject_counts
            .lock()
            .unwrap()
            .get("/v1/ns/{ns}/claim")
            .copied()
            .unwrap_or(0)
            >= 4
    );
    // Canonical key accepted; row_bytes enforced once registered.
    let desc = json!({"ns_id":"ns1","fmt":1,"created_by":"i","created_at":"t","fields":{"model_fp":"aa","hash_algo":"sha256_cbor"}});
    let (s, _) = send(
        &app,
        "POST",
        "/v1/ns/ns1/register",
        None,
        Some(json!({"instance":"i","descriptor":desc,"row_bytes":64})),
    )
    .await;
    assert_eq!(s, 200);
    let (s, v) = send(
        &app,
        "POST",
        "/v1/ns/ns1/publish",
        None,
        Some(json!({"owner":"i","objs":[{"key":k("rb"),"len":4,"pos":0,"parent":"-","class":"auto","xxh3":"aa"}]})),
    )
    .await;
    assert_eq!(s, 200);
    assert_eq!(v["skipped"], 1, "len must match row_bytes");
    let (s, v) = send(
        &app,
        "POST",
        "/v1/ns/ns1/publish",
        None,
        Some(json!({"owner":"i","objs":[{"key":k("rb"),"len":64,"pos":0,"parent":"-","class":"auto","xxh3":"aa"}]})),
    )
    .await;
    assert_eq!(s, 200);
    assert_eq!(v["published"], 1);

    // Strict: any invalid element returns 400 and leaves state unchanged.
    let (app_s, state_s) = build(true);
    let before_metrics = state_s
        .metrics
        .strict_would_reject_counts
        .lock()
        .unwrap()
        .clone();
    for key in [&short, &upper, &lead] {
        let (s, v) = send(
            &app_s,
            "POST",
            "/v1/ns/ns1/claim",
            None,
            Some(json!({"owner":"i","keys":[key]})),
        )
        .await;
        assert_eq!(s, 400, "{v}");
        assert_eq!(v["error"], "invalid_request");
    }
    let (s, _) = send(
        &app_s,
        "POST",
        "/v1/ns/ns1/publish",
        None,
        Some(json!({"owner":"i","objs":[{"key":"foo","len":4294967295u32,"pos":0,"parent":"-","class":"bogus","xxh3":"aa"}]})),
    )
    .await;
    assert_eq!(s, 400);
    assert!(state_s.namespaces.read().unwrap().is_empty());
    assert_eq!(
        *state_s.metrics.strict_would_reject_counts.lock().unwrap(),
        before_metrics,
        "metric only counts non-strict would-reject requests"
    );
}

#[tokio::test]
async fn c129_report_requires_write_gate() {
    let (app, state) = app(None);
    state.ensure_ns("ns1");
    let key = k("k1");
    let meta = kvs3_common::proto::ObjMeta {
        key: key.clone(),
        len: 4,
        pos: 0,
        parent: "-".into(),
        class: "auto".into(),
        xxh3: "aa".into(),
        durability: String::new(),
        seg: String::new(),
        seg_off: 0,
        mac: String::new(),
    };
    state.publish("ns1", "i", std::slice::from_ref(&meta), 100);
    state.boot.put_ns(
        "ns1",
        crate::boot::NsLoad {
            gate: crate::boot::Gate::ReadOnly("truncated"),
            truncated: Some("truncated".into()),
            attempts: 1,
            next_at_ms: 0,
            first_at_ms: 0,
        },
        None,
    );
    let rep = json!({
        "instance":"i",
        "corrupt":[{"key":key,"reason":"xxh3"}]
    });
    let (s, v) = send(&app, "POST", "/v1/ns/ns1/report", None, Some(rep)).await;
    assert_eq!(s, 503, "{v}");
    assert_eq!(v["error"], "read_only");
    assert!(matches!(
        state.namespaces.read().unwrap()["ns1"].objs[&key].state,
        crate::state::ObjState::Present
    ));
}

#[tokio::test]
async fn c130_role_middleware_authenticates_before_leader_details() {
    let (app, state) = app(Some("tok-0123456789abcdef"));
    state.lease_state.set_role(crate::lease::Role::Standby);
    state
        .lease_state
        .set_holder("other-holder", "http://leader:7070");
    let (s, v) = send(&app, "GET", "/v1/ns/ns1/snapshot?format=json", None, None).await;
    assert_eq!(
        s, 401,
        "unauthenticated standby probe must not leak leader: {v}"
    );
    assert!(v.get("leader").is_none());
    assert!(v.get("holder").is_none());
    let (s, v) = send(
        &app,
        "GET",
        "/v1/ns/ns1/snapshot?format=json",
        Some("tok-0123456789abcdef"),
        None,
    )
    .await;
    assert_eq!(s, 421, "{v}");
    assert_eq!(v["error"], "not_leader");
    assert_eq!(v["leader"], "http://leader:7070");
}
