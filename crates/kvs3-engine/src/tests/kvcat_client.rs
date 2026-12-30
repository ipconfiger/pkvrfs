use super::*;
use serde_json::json;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn one_shot(body: &'static str, status: &'static str) -> String {
    one_shot_delay(body, status, 0).await
}

async fn one_shot_delay(body: &'static str, status: &'static str, delay_ms: u64) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut s, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf).await;
            if delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = s.write_all(resp.as_bytes()).await;
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn snapshot_and_errors() {
    let url = one_shot(r#"{"ns":"n","seq":1,"keys":0,"filter":null}"#, "200 OK").await;
    let c = KvcatClient::new(&url, None);
    let snap = c.snapshot("n").await.unwrap();
    assert_eq!(snap.seq, 1);
    assert_eq!(snap.ns, "n");
    // Binary snapshot via snapfmt is also accepted.
    let snap_struct = Snapshot {
        ns: "n".into(),
        seq: 4,
        keys: 2,
        filter: None,
        built_at_ms: 0,
    };
    let bin = kvs3_common::snapfmt::encode_snapshot_binary(&snap_struct).unwrap();
    let body: &'static [u8] = Box::leak(bin.into_boxed_slice());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut s, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let _ = s.read(&mut buf).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = s.write_all(head.as_bytes()).await;
            let _ = s.write_all(body).await;
        }
    });
    let c = KvcatClient::new(&format!("http://{addr}"), None);
    let snap = c.snapshot("n").await.unwrap();
    assert_eq!(snap.seq, 4);
    let url = one_shot(r#"{"error":"x","message":"y"}"#, "404 Not Found").await;
    let c = KvcatClient::new(&url, None);
    assert!(c.snapshot("n").await.is_err());
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    drop(l);
    let c = KvcatClient::new(&format!("http://{addr}"), None);
    assert!(c.snapshot("n").await.is_err());
}

#[tokio::test]
async fn timeout_is_configurable_and_defaults_to_5s() {
    let c = KvcatClient::new("http://127.0.0.1:1", None);
    assert_eq!(c.timeout_ms, 5000);
    let url = one_shot_delay(
        r#"{"ns":"n","seq":1,"keys":0,"filter":null}"#,
        "200 OK",
        300,
    )
    .await;
    let fast = KvcatClient::with_timeout_ms(&url, None, 50);
    assert_eq!(fast.timeout_ms, 50);
    assert!(fast.snapshot("n").await.is_err());
    // Default timeout (5000ms) tolerates the same slow snapshot.
    let url = one_shot_delay(
        r#"{"ns":"n","seq":1,"keys":0,"filter":null}"#,
        "200 OK",
        150,
    )
    .await;
    let slow = KvcatClient::new(&url, None);
    assert_eq!(slow.snapshot("n").await.unwrap().seq, 1);
}

#[tokio::test]
async fn delta_410_and_200() {
    let url = one_shot(r#"{"error":"too_far_behind","oldest_seq":5}"#, "410 Gone").await;
    let c = KvcatClient::new(&url, None);
    match c.delta("n", 0).await.unwrap() {
        DeltaResult::TooFarBehind(t) => assert_eq!(t.oldest_seq, 5),
        _ => panic!("expected 410"),
    }
    let url = one_shot(r#"{"seq":3,"adds":[],"removes":[]}"#, "200 OK").await;
    let c = KvcatClient::new(&url, None);
    match c.delta("n", 0).await.unwrap() {
        DeltaResult::Delta(d) => assert_eq!(d.seq, 3),
        _ => panic!("expected delta"),
    }
    let url = one_shot(r#"{}"#, "500 Error").await;
    let c = KvcatClient::new(&url, None);
    assert!(c.delta("n", 0).await.is_err());
}

#[tokio::test]
async fn claim_publish_report_register_heartbeat() {
    let url = one_shot(r#"{"results":["granted"]}"#, "200 OK").await;
    let c = KvcatClient::new(&url, None);
    assert_eq!(
        c.claim("n", "i", 60, &["k".into()]).await.unwrap(),
        vec![ClaimStatus::Granted]
    );
    // All statuses plus an unknown future value are tolerated via serde(other).
    let url = one_shot(
        r#"{"results":["granted","busy","tombstoned","exists","future_status"]}"#,
        "200 OK",
    )
    .await;
    let c = KvcatClient::new(&url, None);
    assert_eq!(
        c.claim("n", "i", 60, &["k".into()]).await.unwrap(),
        vec![
            ClaimStatus::Granted,
            ClaimStatus::Busy,
            ClaimStatus::Tombstoned,
            ClaimStatus::Exists,
            ClaimStatus::Unknown
        ]
    );
    // Release path with borrowed body serialization.
    let url = one_shot(r#"{"released":2}"#, "200 OK").await;
    let c = KvcatClient::new(&url, None);
    assert_eq!(c.release("n", "i", &["k".into()]).await.unwrap(), 2);
    // Error statuses for release/register paths.
    let url = one_shot(r#"{}"#, "500 Error").await;
    let c = KvcatClient::new(&url, None);
    assert!(c.release("n", "i", &[]).await.is_err());
    let url = one_shot(r#"{"published":1,"skipped":0}"#, "200 OK").await;
    let c = KvcatClient::new(&url, None);
    c.publish("n", "i", &[]).await.unwrap();
    let url = one_shot(r#"{"frontier_counts":[{"key":"k","count":2}]}"#, "200 OK").await;
    let c = KvcatClient::new(&url, None);
    let r = c.report("n", &ReportRequest::default()).await.unwrap();
    assert_eq!(r.frontier_counts[0].count, 2);
    let url = one_shot(r#"{"status":"ok"}"#, "200 OK").await;
    let c = KvcatClient::new(&url, None);
    let (status, r) = c.register("n", "i", &json!({})).await.unwrap();
    assert_eq!((status, r.status.as_str()), (200, "ok"));
    let url = one_shot(
        r#"{"status":"mismatch","fields":["model_fp"]}"#,
        "409 Conflict",
    )
    .await;
    let c = KvcatClient::new(&url, None);
    let (status, r) = c.register("n", "i", &json!({})).await.unwrap();
    assert_eq!((status, r.fields), (409, vec!["model_fp".to_string()]));
    let hb = r#"{"read_grant_bytes_per_s":1.0,"write_grant_bytes_per_s":2.0,"read_enabled":true,"write_enabled":true,"epoch":2,"epoch_ok":false,"share_ttl_s":5,"generation":"gen-x","weights_version":"wv2"}"#;
    let url = one_shot(hb, "200 OK").await;
    let c = KvcatClient::new(&url, None);
    let reply = c
        .heartbeat_meta("i", &HeartbeatRequest::default())
        .await
        .unwrap();
    assert_eq!(reply.resp.epoch, 2);
    assert!(!reply.resp.epoch_ok);
    assert_eq!(reply.resp.generation, "gen-x");
    assert_eq!(reply.weights_version.as_deref(), Some("wv2"));
    let url = one_shot(r#"{"epoch":3,"generation":"gen-y"}"#, "200 OK").await;
    let c = KvcatClient::new(&url, None);
    assert_eq!(c.epoch_info().await.unwrap(), (3, "gen-y".into()));
    let url = one_shot(r#"{"epoch":3}"#, "200 OK").await;
    let c = KvcatClient::new(&url, None);
    assert_eq!(c.epoch().await.unwrap(), 3);
    let url = one_shot(r#"{}"#, "500 Error").await;
    let c = KvcatClient::new(&url, None);
    assert!(c.claim("n", "i", 60, &[]).await.is_err());
    let url = one_shot(r#"{}"#, "500 Error").await;
    let c = KvcatClient::new(&url, None);
    assert!(c.publish("n", "i", &[]).await.is_err());
    let url = one_shot(r#"{}"#, "500 Error").await;
    let c = KvcatClient::new(&url, None);
    assert!(c.report("n", &ReportRequest::default()).await.is_err());
    let url = one_shot(r#"{}"#, "500 Error").await;
    let c = KvcatClient::new(&url, None);
    assert!(c
        .heartbeat("i", &HeartbeatRequest::default())
        .await
        .is_err());
    // Non-JSON error status reports status, not parse failure.
    let url = one_shot("oops", "413 Payload Too Large").await;
    let c = KvcatClient::new(&url, None);
    let e = c.publish("n", "i", &[]).await.unwrap_err();
    assert!(e.contains("413"), "{e}");
    // Segmap lookup: request body keys, parsed entries, and error status.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let captured = Arc::new(std::sync::Mutex::new(String::new()));
    let captured2 = captured.clone();
    tokio::spawn(async move {
        if let Ok((mut s, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).await.unwrap_or(0);
            *captured2.lock().unwrap() = String::from_utf8_lossy(&buf[..n]).to_string();
            let body = r#"{"entries":[{"key":"k1","seg":"seg/ns/aa/bb/1-inst-j-0.seg","seg_off":64,"xxh3":"00","mac":"mm","durability":"temp"}]}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = s.write_all(resp.as_bytes()).await;
        }
    });
    let c = KvcatClient::new(&format!("http://{addr}"), None);
    let entries = c.segmap("ns", &["k1".to_string()]).await.unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].key, "k1");
    assert_eq!(entries[0].seg_off, 64);
    assert_eq!(entries[0].durability, "temp");
    let req_text = captured.lock().unwrap().clone();
    assert!(req_text.starts_with("POST /v1/ns/ns/segmap "), "{req_text}");
    assert!(req_text.contains(r#""keys":["k1"]"#), "{req_text}");
    let url = one_shot(r#"{"error":"x"}"#, "500 Error").await;
    let c = KvcatClient::new(&url, None);
    let e = c.segmap("ns", &["k".into()]).await.unwrap_err();
    assert!(e.contains("500"), "{e}");
}

#[tokio::test]
async fn c124_two_line_token_reloads_after_401() {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::temp_dir().join(format!(
        "kvs3-token-{}-{}.txt",
        std::process::id(),
        kvs3_common::clock::now_ms()
    ));
    std::fs::write(
        &path,
        "tok-new
tok-old
",
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen2 = seen.clone();
    tokio::spawn(async move {
        for status in ["401 Unauthorized", "200 OK"] {
            if let Ok((mut s, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                seen2
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&buf[..n]).to_string());
                let body = if status.starts_with("200") {
                    r#"{"ns":"n","seq":1,"keys":0,"filter":null}"#
                } else {
                    r#"{"error":"unauthorized"}"#
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        }
    });
    let c = KvcatClient::with_endpoints_tls_token_path(
        vec![format!("http://{addr}")],
        Some("tok-stale".into()),
        2000,
        None,
        Some(path.to_string_lossy().into_owned()),
    )
    .unwrap();
    assert_eq!(c.snapshot("n").await.unwrap().seq, 1);
    let reqs = seen.lock().unwrap().clone();
    assert_eq!(reqs.len(), 2);
    assert!(reqs[0]
        .to_ascii_lowercase()
        .contains("authorization: bearer tok-stale"));
    assert!(reqs[1]
        .to_ascii_lowercase()
        .contains("authorization: bearer tok-new"));
    let _ = std::fs::remove_file(&path);
}

#[tokio::test]
async fn c120_c121_register_error_bodies_parse_without_descriptor_block() {
    let url = one_shot(r#"{"error":"duplicate_instance"}"#, "409 Conflict").await;
    let c = KvcatClient::new(&url, None);
    let (status, resp) = c
        .register_req("n", &RegisterRequest::default())
        .await
        .unwrap();
    assert_eq!(status, 409);
    assert_eq!(resp.status, "duplicate_instance");
    assert_eq!(resp.fields, vec!["instance".to_string()]);
    let url = one_shot(r#"{"error":"identity_mismatch"}"#, "403 Forbidden").await;
    let c = KvcatClient::new(&url, None);
    let e = c
        .register_req("n", &RegisterRequest::default())
        .await
        .unwrap_err();
    assert!(e.contains("identity_mismatch"), "{e}");
}
