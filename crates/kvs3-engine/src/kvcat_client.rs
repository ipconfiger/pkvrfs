use std::collections::BTreeMap;
use std::time::Duration;

use kvs3_common::proto::*;
use kvs3_common::s3::http1::HttpClient;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};

pub enum DeltaResult {
    Delta(Delta),
    TooFarBehind(TooFarBehind),
}

pub struct KvcatClient {
    client: HttpClient,
    base: String,
    pub timeout_ms: u64,
    token: Option<String>,
}

impl KvcatClient {
    pub fn new(base_url: &str, token: Option<String>) -> Self {
        Self {
            client: HttpClient::default(),
            base: base_url.trim_end_matches('/').to_string(),
            timeout_ms: 200,
            token,
        }
    }

    async fn raw(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, Vec<u8>), String> {
        let url = format!("{}{}", self.base, path);
        let mut headers: BTreeMap<String, String> = BTreeMap::new();
        if let Some(tok) = &self.token {
            headers.insert("authorization".into(), format!("Bearer {tok}"));
        }
        let data = match body {
            Some(v) => {
                headers.insert("content-type".into(), "application/json".into());
                Some(serde_json::to_vec(v).map_err(|e| e.to_string())?)
            }
            None => None,
        };
        let fut = self.client.request(method, &url, &headers, data.as_deref());
        let resp = tokio::time::timeout(Duration::from_millis(self.timeout_ms), fut)
            .await
            .map_err(|_| "timeout".to_string())?
            .map_err(|e| e.to_string())?;
        Ok((resp.status, resp.body))
    }

    async fn request_json<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, T), String> {
        let (status, bytes) = self.raw(method, path, body).await?;
        let parsed: T = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        Ok((status, parsed))
    }

    pub async fn snapshot(&self, ns: &str) -> Result<Snapshot, String> {
        let (status, snap): (u16, Snapshot) = self
            .request_json("GET", &format!("/v1/ns/{ns}/snapshot"), None)
            .await?;
        if status != 200 {
            return Err(format!("snapshot status {status}"));
        }
        Ok(snap)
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
    ) -> Result<Vec<String>, String> {
        let body = json!({"owner": owner, "ttl_s": ttl_s, "keys": keys});
        let (status, resp): (u16, ClaimResponse) = self
            .request_json("POST", &format!("/v1/ns/{ns}/claim"), Some(&body))
            .await?;
        if status != 200 {
            return Err(format!("claim status {status}"));
        }
        Ok(resp.results)
    }

    pub async fn release(&self, ns: &str, owner: &str, keys: &[String]) -> Result<u64, String> {
        let body = json!({"owner": owner, "keys": keys});
        let (status, resp): (u16, ReleaseResponse) = self
            .request_json("POST", &format!("/v1/ns/{ns}/claim/release"), Some(&body))
            .await?;
        if status != 200 {
            return Err(format!("release status {status}"));
        }
        Ok(resp.released)
    }

    pub async fn epoch(&self) -> Result<u64, String> {
        let (status, resp): (u16, EpochResponse) =
            self.request_json("GET", "/v1/epoch", None).await?;
        if status != 200 {
            return Err(format!("epoch status {status}"));
        }
        Ok(resp.epoch)
    }

    pub async fn publish(&self, ns: &str, owner: &str, objs: &[ObjMeta]) -> Result<(), String> {
        let body = json!({"owner": owner, "objs": objs});
        let (status, _res): (u16, PublishResponse) = self
            .request_json("POST", &format!("/v1/ns/{ns}/publish"), Some(&body))
            .await?;
        if status != 200 {
            return Err(format!("publish status {status}"));
        }
        Ok(())
    }

    pub async fn report(&self, ns: &str, req: &ReportRequest) -> Result<ReportResponse, String> {
        let body = serde_json::to_value(req).map_err(|e| e.to_string())?;
        let (status, resp): (u16, ReportResponse) = self
            .request_json("POST", &format!("/v1/ns/{ns}/report"), Some(&body))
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
        let body = json!({"instance": instance, "descriptor": descriptor});
        self.request_json("POST", &format!("/v1/ns/{ns}/register"), Some(&body))
            .await
    }

    pub async fn heartbeat(
        &self,
        id: &str,
        req: &HeartbeatRequest,
    ) -> Result<HeartbeatResponse, String> {
        let body = serde_json::to_value(req).map_err(|e| e.to_string())?;
        let (status, resp): (u16, HeartbeatResponse) = self
            .request_json(
                "POST",
                &format!("/v1/instances/{id}/heartbeat"),
                Some(&body),
            )
            .await?;
        if status != 200 {
            return Err(format!("heartbeat status {status}"));
        }
        Ok(resp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn one_shot(body: &'static str, status: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut s, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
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
        let url = one_shot(r#"{"error":"x","message":"y"}"#, "404 Not Found").await;
        let c = KvcatClient::new(&url, None);
        assert!(c.snapshot("n").await.is_err());
        // Connection refused yields error.
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        drop(l);
        let c = KvcatClient::new(&format!("http://{addr}"), None);
        assert!(c.snapshot("n").await.is_err());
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
            vec!["granted".to_string()]
        );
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
        let hb = r#"{"read_grant_bytes_per_s":1.0,"write_grant_bytes_per_s":2.0,"read_enabled":true,"write_enabled":true,"epoch":2,"epoch_ok":false,"share_ttl_s":5}"#;
        let url = one_shot(hb, "200 OK").await;
        let c = KvcatClient::new(&url, None);
        let r = c
            .heartbeat("i", &HeartbeatRequest::default())
            .await
            .unwrap();
        assert_eq!(r.epoch, 2);
        assert!(!r.epoch_ok);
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
    }
}
