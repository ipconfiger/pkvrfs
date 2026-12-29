//! record: pass-through proxy between the engine and kvcat. Records route,
//! method, request/response body bytes and timing for later comparison.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use axum::Router;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecordEntry {
    pub started_ms: u64,
    pub route: String,
    pub method: String,
    pub req_bytes: u64,
    pub resp_bytes: u64,
    pub status: u16,
    pub duration_us: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Profile {
    pub schema: String,
    pub started_at_ms: u64,
    pub duration_s: f64,
    pub entries: Vec<RecordEntry>,
}

pub struct RecordState {
    upstream: String,
    entries: Mutex<Vec<RecordEntry>>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn route_pattern(path: &str) -> String {
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    match parts.as_slice() {
        ["v1", "healthz"] => "/v1/healthz".into(),
        ["v1", "readyz"] => "/v1/readyz".into(),
        ["metrics"] => "/metrics".into(),
        ["v1", "ns", _, "snapshot"] => "/v1/ns/{ns}/snapshot".into(),
        ["v1", "ns", _, "delta"] => "/v1/ns/{ns}/delta".into(),
        ["v1", "ns", _, "claim"] => "/v1/ns/{ns}/claim".into(),
        ["v1", "ns", _, "claim", "release"] => "/v1/ns/{ns}/claim/release".into(),
        ["v1", "ns", _, "publish"] => "/v1/ns/{ns}/publish".into(),
        ["v1", "ns", _, "segmap"] => "/v1/ns/{ns}/segmap".into(),
        ["v1", "ns", _, "report"] => "/v1/ns/{ns}/report".into(),
        ["v1", "ns", _, "register"] => "/v1/ns/{ns}/register".into(),
        ["v1", "instances", _, "heartbeat"] => "/v1/instances/{id}/heartbeat".into(),
        ["v1", "epoch"] => "/v1/epoch".into(),
        _ => "/other".into(),
    }
}

fn decode_chunked(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < raw.len() {
        let Some(end_line) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_line = String::from_utf8_lossy(&raw[pos..pos + end_line]);
        let size_str = size_line.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size_str, 16) else {
            break;
        };
        pos += end_line + 2;
        if size == 0 {
            break;
        }
        if pos + size > raw.len() {
            out.extend_from_slice(&raw[pos..]);
            break;
        }
        out.extend_from_slice(&raw[pos..pos + size]);
        pos += size;
        if raw.get(pos..pos + 2) == Some(b"\r\n") {
            pos += 2;
        }
    }
    out
}

struct Forwarded {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

async fn forward(
    upstream: &str,
    method: &str,
    path_q: &str,
    req_headers: &axum::http::HeaderMap,
    body: &[u8],
) -> Result<Forwarded, String> {
    let authority = upstream
        .strip_prefix("http://")
        .ok_or_else(|| format!("only http upstream supported: {upstream}"))?
        .trim_end_matches('/');
    let mut stream = TcpStream::connect(authority)
        .await
        .map_err(|e| format!("connect {authority}: {e}"))?;
    let mut head =
        format!("{method} {path_q} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n");
    for (name, value) in req_headers.iter() {
        let n = name.as_str();
        if matches!(
            n,
            "host" | "connection" | "content-length" | "transfer-encoding" | "proxy-connection"
        ) {
            continue;
        }
        if let Ok(v) = value.to_str() {
            head.push_str(&format!("{n}: {v}\r\n"));
        }
    }
    head.push_str(&format!("content-length: {}\r\n\r\n", body.len()));
    let work = async {
        stream
            .write_all(head.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        if !body.is_empty() {
            stream.write_all(body).await.map_err(|e| e.to_string())?;
        }
        stream.flush().await.map_err(|e| e.to_string())?;
        let mut raw = Vec::new();
        stream
            .read_to_end(&mut raw)
            .await
            .map_err(|e| e.to_string())?;
        Ok::<Vec<u8>, String>(raw)
    };
    let raw = tokio::time::timeout(Duration::from_secs(300), work)
        .await
        .map_err(|_| "upstream timeout".to_string())??;
    let Some(hdr_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err("upstream response missing header end".into());
    };
    let head_str = String::from_utf8_lossy(&raw[..hdr_end]);
    let mut lines = head_str.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("bad status line: {status_line}"))?;
    let mut headers = Vec::new();
    let mut chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let v = v.trim().to_string();
            if kl == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
            if matches!(
                kl.as_str(),
                "connection" | "transfer-encoding" | "content-length"
            ) {
                continue;
            }
            headers.push((kl, v));
        }
    }
    let raw_body = &raw[hdr_end + 4..];
    let body = if chunked {
        decode_chunked(raw_body)
    } else {
        raw_body.to_vec()
    };
    Ok(Forwarded {
        status,
        headers,
        body,
    })
}

async fn proxy(State(st): State<Arc<RecordState>>, req: Request) -> Response {
    let method = req.method().as_str().to_string();
    let path = req.uri().path().to_string();
    let path_q = req
        .uri()
        .path_and_query()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| path.clone());
    let headers = req.headers().clone();
    let started_ms = now_ms();
    let t0 = Instant::now();
    let body = match axum::body::to_bytes(req.into_body(), 128 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            return Response::builder()
                .status(StatusCode::BAD_REQUEST)
                .body(Body::from(format!("bad body: {e}")))
                .unwrap()
        }
    };
    let fwd = forward(&st.upstream, &method, &path_q, &headers, &body).await;
    let duration_us = t0.elapsed().as_micros().min(u64::MAX as u128) as u64;
    match fwd {
        Ok(resp) => {
            st.entries.lock().unwrap().push(RecordEntry {
                started_ms,
                route: route_pattern(&path),
                method,
                req_bytes: body.len() as u64,
                resp_bytes: resp.body.len() as u64,
                status: resp.status,
                duration_us,
            });
            let mut builder = Response::builder()
                .status(StatusCode::from_u16(resp.status).unwrap_or(StatusCode::BAD_GATEWAY));
            for (k, v) in resp.headers {
                if let (Ok(name), Ok(value)) = (
                    HeaderName::from_bytes(k.as_bytes()),
                    HeaderValue::from_str(&v),
                ) {
                    builder = builder.header(name, value);
                }
            }
            builder
                .body(Body::from(Bytes::from(resp.body)))
                .unwrap_or_else(|_| {
                    Response::builder()
                        .status(StatusCode::BAD_GATEWAY)
                        .body(Body::empty())
                        .unwrap()
                })
        }
        Err(e) => {
            st.entries.lock().unwrap().push(RecordEntry {
                started_ms,
                route: route_pattern(&path),
                method,
                req_bytes: body.len() as u64,
                resp_bytes: 0,
                status: 502,
                duration_us,
            });
            Response::builder()
                .status(StatusCode::BAD_GATEWAY)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(format!(
                    "{{\"error\":\"proxy_error\",\"message\":\"{}\"}}",
                    e.replace('"', "'")
                )))
                .unwrap()
        }
    }
}

pub async fn run(
    upstream: String,
    listen: String,
    out: String,
    duration_s: f64,
) -> Result<(), String> {
    let _ = CONTENT_LENGTH;
    let st = Arc::new(RecordState {
        upstream,
        entries: Mutex::new(Vec::new()),
    });
    let app = Router::new().fallback(proxy).with_state(st.clone());
    let listener = tokio::net::TcpListener::bind(&listen)
        .await
        .map_err(|e| format!("bind {listen}: {e}"))?;
    eprintln!(
        "record listening on {listen} upstream={} out={out}",
        st.upstream
    );
    let started_at_ms = now_ms();
    let t0 = Instant::now();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let serve = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await
            .map_err(|e| e.to_string())
    });
    if duration_s > 0.0 {
        tokio::time::sleep(Duration::from_secs_f64(duration_s)).await;
    } else {
        let _ = tokio::signal::ctrl_c().await;
    }
    let elapsed = t0.elapsed().as_secs_f64();
    let _ = tx.send(());
    let _ = serve.await;
    let entries = st.entries.lock().unwrap().clone();
    let profile = Profile {
        schema: "kvs3-profile/1".into(),
        started_at_ms,
        duration_s: elapsed.max(0.001),
        entries,
    };
    let json = serde_json::to_vec_pretty(&profile).map_err(|e| e.to_string())?;
    if out == "-" {
        println!("{}", String::from_utf8_lossy(&json));
    } else {
        std::fs::write(&out, &json).map_err(|e| format!("write {out}: {e}"))?;
    }
    eprintln!(
        "record: entries={} duration_s={:.3}",
        profile.entries.len(),
        profile.duration_s
    );
    Ok(())
}

pub fn parse_cli(args: &[String]) -> Result<(String, String, String, f64), String> {
    let mut upstream = "http://127.0.0.1:7070".to_string();
    let mut listen = "127.0.0.1:7071".to_string();
    let mut out = "profile.json".to_string();
    let mut duration_s = 0.0f64;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--upstream" => {
                i += 1;
                upstream = args.get(i).cloned().ok_or("missing --upstream value")?;
            }
            "--listen" => {
                i += 1;
                listen = args.get(i).cloned().ok_or("missing --listen value")?;
            }
            "--out" => {
                i += 1;
                out = args.get(i).cloned().ok_or("missing --out value")?;
            }
            "--duration-s" => {
                i += 1;
                duration_s = args
                    .get(i)
                    .and_then(|s| s.parse().ok())
                    .ok_or("bad --duration-s")?;
            }
            other => return Err(format!("unknown argument {other}")),
        }
        i += 1;
    }
    Ok((upstream, listen, out, duration_s))
}

#[allow(dead_code)]
fn _keep_btreemap_import(_v: BTreeMap<String, String>) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_patterns_normalize() {
        assert_eq!(route_pattern("/v1/ns/abc/snapshot"), "/v1/ns/{ns}/snapshot");
        assert_eq!(
            route_pattern("/v1/instances/i1/heartbeat"),
            "/v1/instances/{id}/heartbeat"
        );
        assert_eq!(
            route_pattern("/v1/ns/x/claim/release"),
            "/v1/ns/{ns}/claim/release"
        );
        assert_eq!(route_pattern("/other"), "/other");
    }

    #[test]
    fn chunked_decode_works() {
        let raw = b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
        assert_eq!(decode_chunked(raw), b"Wikipedia");
    }
}
