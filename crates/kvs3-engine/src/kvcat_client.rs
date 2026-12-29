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
#[path = "tests/kvcat_client.rs"]
mod tests;
