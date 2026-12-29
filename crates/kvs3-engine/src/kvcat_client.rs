use std::collections::BTreeMap;
use std::time::Duration;

use kvs3_common::proto::*;
use kvs3_common::s3::http1::HttpClient;
use kvs3_common::snapfmt::{decode_snapshot_bytes, DecodedSnapshot};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_TIMEOUT_MS: u64 = 5000;

/// Claim result for one key, parsed directly into an enum so put.rs never
/// allocates/copies per-key status Strings. Unknown future values map to
/// `Unknown` and are handled as a skip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClaimStatus {
    Granted,
    Busy,
    Tombstoned,
    Exists,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize)]
struct ClaimWire {
    results: Vec<ClaimStatus>,
}

#[derive(Serialize)]
struct ClaimBody<'a> {
    owner: &'a str,
    ttl_s: u64,
    keys: &'a [String],
}

#[derive(Serialize)]
struct ReleaseBody<'a> {
    owner: &'a str,
    keys: &'a [String],
}

#[derive(Serialize)]
struct PublishBody<'a> {
    owner: &'a str,
    objs: &'a [ObjMeta],
}

pub enum DeltaResult {
    Delta(Delta),
    TooFarBehind(TooFarBehind),
}

pub struct HeartbeatReply {
    pub resp: HeartbeatResponse,
    pub weights_version: Option<String>,
}

#[derive(Deserialize)]
struct HeartbeatWire {
    #[serde(flatten)]
    resp: HeartbeatResponse,
    #[serde(default)]
    weights_version: Option<String>,
}

pub struct KvcatClient {
    client: HttpClient,
    base: String,
    pub timeout_ms: u64,
    token: Option<String>,
}

impl KvcatClient {
    pub fn new(base_url: &str, token: Option<String>) -> Self {
        Self::with_timeout_ms(base_url, token, DEFAULT_TIMEOUT_MS)
    }

    /// Construct a client with a configurable default per-call timeout (ms).
    /// Applies to snapshot/delta/claim/release/epoch/publish/report/register/
    /// heartbeat alike; the old fixed 200 ms timeout is gone (R2-03).
    pub fn with_timeout_ms(base_url: &str, token: Option<String>, timeout_ms: u64) -> Self {
        Self {
            client: HttpClient::default(),
            base: base_url.trim_end_matches('/').to_string(),
            timeout_ms: timeout_ms.max(1),
            token,
        }
    }

    async fn raw_bytes_timeout(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        timeout_ms: u64,
    ) -> Result<(u16, Vec<u8>), String> {
        let url = format!("{}{}", self.base, path);
        let mut headers: BTreeMap<String, String> = BTreeMap::new();
        if let Some(tok) = &self.token {
            headers.insert("authorization".into(), format!("Bearer {tok}"));
        }
        if body.is_some() {
            headers.insert("content-type".into(), "application/json".into());
        }
        let fut = self.client.request(method, &url, &headers, body);
        let resp = tokio::time::timeout(Duration::from_millis(timeout_ms.max(1)), fut)
            .await
            .map_err(|_| "timeout".to_string())?
            .map_err(|e| e.to_string())?;
        Ok((resp.status, resp.body))
    }

    async fn raw_timeout(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        timeout_ms: u64,
    ) -> Result<(u16, Vec<u8>), String> {
        let data = match body {
            Some(v) => Some(serde_json::to_vec(v).map_err(|e| e.to_string())?),
            None => None,
        };
        self.raw_bytes_timeout(method, path, data.as_deref(), timeout_ms)
            .await
    }

    async fn raw(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, Vec<u8>), String> {
        self.raw_timeout(method, path, body, self.timeout_ms).await
    }

    async fn request_json_bytes_timeout<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        timeout_ms: u64,
    ) -> Result<(u16, T), String> {
        let (status, bytes) = self
            .raw_bytes_timeout(method, path, body, timeout_ms)
            .await?;
        match serde_json::from_slice::<T>(&bytes) {
            Ok(parsed) => Ok((status, parsed)),
            Err(e) => {
                if !(200..300).contains(&status) {
                    Err(format!("status {status} (non-JSON body: {e})"))
                } else {
                    Err(e.to_string())
                }
            }
        }
    }

    async fn request_json<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, T), String> {
        self.request_json_timeout(method, path, body, self.timeout_ms)
            .await
    }

    async fn request_json_timeout<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        timeout_ms: u64,
    ) -> Result<(u16, T), String> {
        let data = match body {
            Some(v) => Some(serde_json::to_vec(v).map_err(|e| e.to_string())?),
            None => None,
        };
        self.request_json_bytes_timeout(method, path, data.as_deref(), timeout_ms)
            .await
    }

    pub async fn snapshot(&self, ns: &str) -> Result<DecodedSnapshot, String> {
        self.snapshot_timeout(ns, self.timeout_ms).await
    }

    pub async fn snapshot_timeout(
        &self,
        ns: &str,
        timeout_ms: u64,
    ) -> Result<DecodedSnapshot, String> {
        let (status, bytes) = self
            .raw_timeout("GET", &format!("/v1/ns/{ns}/snapshot"), None, timeout_ms)
            .await?;
        if status != 200 {
            return Err(format!("snapshot status {status}"));
        }
        decode_snapshot_bytes(&bytes)
    }

    pub async fn delta(&self, ns: &str, since: u64) -> Result<DeltaResult, String> {
        let path = format!("/v1/ns/{ns}/delta?since={since}");
        let (status, bytes) = self.raw("GET", &path, None).await?;
        if status == 410 {
            let t: TooFarBehind = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            return Ok(DeltaResult::TooFarBehind(t));
        }
        if status != 200 {
            return Err(format!("delta status {status}"));
        }
        let d: Delta = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        Ok(DeltaResult::Delta(d))
    }

    pub async fn claim(
        &self,
        ns: &str,
        owner: &str,
        ttl_s: u64,
        keys: &[String],
    ) -> Result<Vec<ClaimStatus>, String> {
        let body =
            serde_json::to_vec(&ClaimBody { owner, ttl_s, keys }).map_err(|e| e.to_string())?;
        let (status, resp): (u16, ClaimWire) = self
            .request_json_bytes_timeout(
                "POST",
                &format!("/v1/ns/{ns}/claim"),
                Some(&body),
                self.timeout_ms,
            )
            .await?;
        if status != 200 {
            return Err(format!("claim status {status}"));
        }
        Ok(resp.results)
    }

    pub async fn release(&self, ns: &str, owner: &str, keys: &[String]) -> Result<u64, String> {
        let body = serde_json::to_vec(&ReleaseBody { owner, keys }).map_err(|e| e.to_string())?;
        let (status, resp): (u16, ReleaseResponse) = self
            .request_json_bytes_timeout(
                "POST",
                &format!("/v1/ns/{ns}/claim/release"),
                Some(&body),
                self.timeout_ms,
            )
            .await?;
        if status != 200 {
            return Err(format!("release status {status}"));
        }
        Ok(resp.released)
    }

    pub async fn epoch_info(&self) -> Result<(u64, String), String> {
        let (status, resp): (u16, EpochResponse) =
            self.request_json("GET", "/v1/epoch", None).await?;
        if status != 200 {
            return Err(format!("epoch status {status}"));
        }
        Ok((resp.epoch, resp.generation))
    }

    pub async fn epoch(&self) -> Result<u64, String> {
        Ok(self.epoch_info().await?.0)
    }

    pub async fn publish(&self, ns: &str, owner: &str, objs: &[ObjMeta]) -> Result<(), String> {
        let body = serde_json::to_vec(&PublishBody { owner, objs }).map_err(|e| e.to_string())?;
        let (status, _res): (u16, PublishResponse) = self
            .request_json_bytes_timeout(
                "POST",
                &format!("/v1/ns/{ns}/publish"),
                Some(&body),
                self.timeout_ms,
            )
            .await?;
        if status != 200 {
            return Err(format!("publish status {status}"));
        }
        Ok(())
    }

    /// Look up segment placement for chunk keys. Returns kvcat's Present
    /// segment entries (non-empty `seg`), in request order; missing/legacy
    /// chunks are omitted.
    pub async fn segmap(&self, ns: &str, keys: &[String]) -> Result<Vec<SegMapEntry>, String> {
        let req = SegMapRequest {
            keys: keys.to_vec(),
        };
        let body = serde_json::to_vec(&req).map_err(|e| e.to_string())?;
        let (status, resp): (u16, SegMapResponse) = self
            .request_json_bytes_timeout(
                "POST",
                &format!("/v1/ns/{ns}/segmap"),
                Some(&body),
                self.timeout_ms,
            )
            .await?;
        if status != 200 {
            return Err(format!("segmap status {status}"));
        }
        Ok(resp.entries)
    }

    pub async fn report(&self, ns: &str, req: &ReportRequest) -> Result<ReportResponse, String> {
        let body = serde_json::to_vec(req).map_err(|e| e.to_string())?;
        let (status, resp): (u16, ReportResponse) = self
            .request_json_bytes_timeout(
                "POST",
                &format!("/v1/ns/{ns}/report"),
                Some(&body),
                self.timeout_ms,
            )
            .await?;
        if status != 200 {
            return Err(format!("report status {status}"));
        }
        Ok(resp)
    }

    pub async fn register(
        &self,
        ns: &str,
        instance: &str,
        descriptor: &Value,
    ) -> Result<(u16, RegisterResponse), String> {
        let req = RegisterRequest {
            instance: instance.to_string(),
            descriptor: descriptor.clone(),
            ..Default::default()
        };
        self.register_req(ns, &req).await
    }

    pub async fn register_req(
        &self,
        ns: &str,
        req: &RegisterRequest,
    ) -> Result<(u16, RegisterResponse), String> {
        let body = serde_json::to_vec(req).map_err(|e| e.to_string())?;
        self.request_json_bytes_timeout(
            "POST",
            &format!("/v1/ns/{ns}/register"),
            Some(&body),
            self.timeout_ms,
        )
        .await
    }

    pub async fn heartbeat_meta(
        &self,
        id: &str,
        req: &HeartbeatRequest,
    ) -> Result<HeartbeatReply, String> {
        let body = serde_json::to_vec(req).map_err(|e| e.to_string())?;
        let (status, bytes) = self
            .raw_bytes_timeout(
                "POST",
                &format!("/v1/instances/{id}/heartbeat"),
                Some(&body),
                self.timeout_ms,
            )
            .await?;
        if status != 200 {
            return Err(format!("heartbeat status {status}"));
        }
        let wire: HeartbeatWire = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        Ok(HeartbeatReply {
            resp: wire.resp,
            weights_version: wire.weights_version,
        })
    }

    pub async fn heartbeat(
        &self,
        id: &str,
        req: &HeartbeatRequest,
    ) -> Result<HeartbeatResponse, String> {
        Ok(self.heartbeat_meta(id, req).await?.resp)
    }
}

#[cfg(test)]
mod tests {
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
}
