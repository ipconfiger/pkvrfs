use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use kvs3_common::proto::*;
use kvs3_common::s3::http1::HttpClient;
use kvs3_common::snapfmt::{decode_snapshot_bytes, DecodedSnapshot};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_TIMEOUT_MS: u64 = 5000;

fn retryable_503_body(body: &[u8]) -> bool {
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    matches!(
        v.get("error").and_then(|x| x.as_str()),
        Some("loading" | "standby" | "draining" | "lease_expired")
    )
}

fn body_timeline(body: &[u8]) -> Option<u64> {
    if body.len() > 65_536 || body.first().copied() != Some(b'{') {
        return None;
    }
    let v: Value = serde_json::from_slice(body).ok()?;
    v.get("timeline").and_then(|x| x.as_u64())
}

fn body_leader(body: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(body).ok()?;
    v.get("leader")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
}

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
    #[serde(skip_serializing_if = "str::is_empty")]
    boot_id: &'a str,
    #[serde(skip_serializing_if = "is_zero_u64")]
    est_ms: u64,
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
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

/// Delta with the issuing timeline (CP-06/§3.4).
pub struct DeltaExt {
    pub delta: Delta,
    pub timeline: u64,
}

pub enum DeltaExtResult {
    Delta(DeltaExt),
    TooFarBehind(TooFarBehind),
}

pub struct HeartbeatReply {
    pub resp: HeartbeatResponse,
    pub weights_version: Option<String>,
    pub read_offer_bytes_per_s: Option<f64>,
    pub read_readers: Option<u32>,
    pub get_permits: Option<u32>,
    pub put_permits: Option<u32>,
    pub timeline: u64,
    pub fork_seq: u64,
    pub durable_seq: u64,
    pub leader: Option<String>,
    pub seg2_rows: u64,
    pub seg2_ok: bool,
}

/// Engine-side DP-07/DP-11 heartbeat extension fields (§3.4).
#[derive(Debug, Clone)]
pub struct HeartbeatExtFields {
    pub boot_id: String,
    pub caps: Vec<String>,
    pub hb_seq: u64,
    pub timeline: u64,
    pub read_used_bytes_per_s: f64,
    pub read_backlog_bytes: u64,
    pub put_backlog_bytes: u64,
    pub tentative_waiters: u32,
    pub get_permits_held: Option<u32>,
    pub get_permits_cap: Option<u32>,
    pub put_permits_held: Option<u32>,
    pub put_permits_cap: Option<u32>,
}

impl Default for HeartbeatExtFields {
    fn default() -> Self {
        Self {
            boot_id: String::new(),
            caps: Vec::new(),
            hb_seq: 0,
            timeline: 0,
            read_used_bytes_per_s: 0.0,
            read_backlog_bytes: 0,
            put_backlog_bytes: 0,
            tentative_waiters: 0,
            get_permits_held: None,
            get_permits_cap: None,
            put_permits_held: None,
            put_permits_cap: None,
        }
    }
}

#[derive(Serialize)]
struct HeartbeatBody<'a> {
    #[serde(flatten)]
    base: &'a HeartbeatRequest,
    boot_id: &'a str,
    caps: &'a [String],
    hb_seq: u64,
    timeline: u64,
    read_used_bytes_per_s: f64,
    read_backlog_bytes: u64,
    put_backlog_bytes: u64,
    tentative_waiters: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    get_permits_held: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    get_permits_cap: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    put_permits_held: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    put_permits_cap: Option<u32>,
}

#[derive(Deserialize)]
struct HeartbeatWire {
    #[serde(flatten)]
    resp: HeartbeatResponse,
    #[serde(default)]
    weights_version: Option<String>,
    #[serde(default)]
    read_offer_bytes_per_s: Option<f64>,
    #[serde(default)]
    read_readers: Option<u32>,
    #[serde(default)]
    get_permits: Option<u32>,
    #[serde(default)]
    put_permits: Option<u32>,
    #[serde(default)]
    timeline: u64,
    #[serde(default)]
    fork_seq: u64,
    #[serde(default)]
    durable_seq: u64,
    #[serde(default)]
    leader: Option<String>,
    #[serde(default)]
    seg2_rows: u64,
    #[serde(default)]
    seg2_ok: bool,
}

#[derive(Deserialize, Default)]
struct PublishWire {
    #[serde(default)]
    published: u64,
    #[serde(default)]
    skipped: u64,
    #[serde(default)]
    seq: u64,
    #[serde(default)]
    timeline: u64,
}

pub struct PublishAck {
    pub published: u64,
    pub skipped: u64,
    pub seq: u64,
    pub timeline: u64,
}

/// Replay ring for acknowledged publishes (AV-07). Entries carry the
/// timeline that acknowledged them so a new primary's durable_seq cannot
/// prematurely drop old-timeline entries.
#[derive(Default)]
pub struct ReplayRing {
    q: std::collections::VecDeque<AckedPublish>,
    pub dropped: u64,
}

pub struct AckedPublish {
    pub ns: String,
    pub tl: u64,
    pub seq: u64,
    pub meta: ObjMeta,
}

impl ReplayRing {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.q.len()
    }

    pub fn is_empty(&self) -> bool {
        self.q.is_empty()
    }

    pub fn on_ack(&mut self, ns: &str, tl: u64, seq: u64, objs: &[ObjMeta]) {
        for o in objs {
            self.q.push_back(AckedPublish {
                ns: ns.to_string(),
                tl,
                seq,
                meta: o.clone(),
            });
        }
        while self.q.len() > 4096 {
            self.q.pop_front();
            self.dropped = self.dropped.saturating_add(1);
        }
    }

    /// Drop only entries from the same namespace/timeline whose seq is
    /// durable.
    pub fn on_durable(&mut self, ns: &str, tl: u64, durable_seq: u64) {
        self.q
            .retain(|e| !(e.ns == ns && e.tl == tl && e.seq != 0 && e.seq <= durable_seq));
    }

    /// Take every entry older than `new_tl` for `ns`, returning those newer
    /// than `fork_seq` for replay.
    pub fn on_timeline(&mut self, ns: &str, new_tl: u64, fork_seq: u64) -> Vec<ObjMeta> {
        let mut out = Vec::new();
        let mut keep = std::collections::VecDeque::with_capacity(self.q.len());
        while let Some(e) = self.q.pop_front() {
            if e.ns == ns && new_tl != 0 && e.tl < new_tl {
                if e.seq > fork_seq {
                    out.push(e.meta);
                }
            } else {
                keep.push_back(e);
            }
        }
        self.q = keep;
        out
    }

    /// 410 without a known fork boundary: take every ring entry for `ns`.
    pub fn take_all(&mut self, ns: &str) -> Vec<ObjMeta> {
        let mut out = Vec::new();
        let mut keep = std::collections::VecDeque::with_capacity(self.q.len());
        while let Some(e) = self.q.pop_front() {
            if e.ns == ns {
                out.push(e.meta);
            } else {
                keep.push_back(e);
            }
        }
        self.q = keep;
        out
    }
}

/// Multi-endpoint catalog client (AV-07): hedged rotation, 421 leader hint,
/// timeline regression rejection and business vs rotate error classification.
pub struct KvcatClient {
    client: HttpClient,
    bases: Vec<String>,
    cur: AtomicUsize,
    max_tl: AtomicU64,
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
        Self::with_endpoints(vec![base_url.to_string()], token, timeout_ms)
    }

    pub fn with_endpoints(bases: Vec<String>, token: Option<String>, timeout_ms: u64) -> Self {
        let mut bases: Vec<String> = bases
            .into_iter()
            .map(|b| b.trim_end_matches('/').to_string())
            .filter(|b| !b.is_empty())
            .collect();
        if bases.is_empty() {
            bases.push("http://127.0.0.1:7070".to_string());
        }
        Self {
            client: HttpClient::default(),
            bases,
            cur: AtomicUsize::new(0),
            max_tl: AtomicU64::new(0),
            timeout_ms: timeout_ms.max(1),
            token,
        }
    }

    pub fn current_base(&self) -> &str {
        let i = self.cur.load(Ordering::Acquire) % self.bases.len();
        &self.bases[i]
    }

    /// Record a leader address from a 421/heartbeat reply if it matches one
    /// of our configured endpoints; foreign addresses are ignored.
    pub fn hint_leader(&self, leader: Option<&str>) {
        if let Some(l) = leader {
            if let Some(i) = self.index_of(l) {
                self.cur.store(i, Ordering::Release);
            }
        }
    }

    fn index_of(&self, leader: &str) -> Option<usize> {
        let norm = |s: &str| {
            s.trim()
                .trim_end_matches('/')
                .trim_start_matches("http://")
                .to_string()
        };
        let want = norm(leader);
        self.bases.iter().position(|b| norm(b) == want)
    }

    fn max_timeline(&self) -> u64 {
        self.max_tl.load(Ordering::Acquire)
    }

    async fn raw_bytes_timeout(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        timeout_ms: u64,
    ) -> Result<(u16, Vec<u8>), String> {
        let mut headers: BTreeMap<String, String> = BTreeMap::new();
        if let Some(tok) = &self.token {
            headers.insert("authorization".into(), format!("Bearer {tok}"));
        }
        if body.is_some() {
            headers.insert("content-type".into(), "application/json".into());
        }
        let total_ms = timeout_ms.max(1);
        if self.bases.len() == 1 {
            let url = format!("{}{}", self.bases[0], path);
            let fut = self.client.request(method, &url, &headers, body);
            let resp = tokio::time::timeout(Duration::from_millis(total_ms), fut)
                .await
                .map_err(|_| "timeout".to_string())?
                .map_err(|e| e.to_string())?;
            return Ok((resp.status, resp.body));
        }
        let deadline = tokio::time::Instant::now() + Duration::from_millis(total_ms);
        let n = self.bases.len();
        let mut next = self.cur.load(Ordering::Acquire) % n;
        let mut last_err = String::from("timeout");
        let mut attempts = 0usize;
        let mut leader_hint: Option<usize> = None;
        loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(last_err);
            }
            let idx = next;
            next = (next + 1) % n;
            let remaining = deadline.saturating_duration_since(now);
            // Hedge after 300 ms so a hung primary cannot consume the budget.
            let attempt_timeout = remaining
                .min(Duration::from_millis(300))
                .max(Duration::from_millis(1));
            let url = format!("{}{}", self.bases[idx], path);
            let fut = self.client.request(method, &url, &headers, body);
            let res = tokio::time::timeout(attempt_timeout, fut).await;
            attempts += 1;
            match res {
                Ok(Ok(resp)) => {
                    let rotate = resp.status == 421
                        || (resp.status == 503 && retryable_503_body(&resp.body));
                    if !rotate {
                        if let Some(tl) = body_timeline(&resp.body) {
                            if tl > 0 {
                                let max = self.max_tl.load(Ordering::Acquire);
                                if tl < max {
                                    last_err = "stale timeline".to_string();
                                    continue;
                                }
                                self.max_tl.fetch_max(tl, Ordering::AcqRel);
                            }
                        }
                        self.cur.store(idx, Ordering::Release);
                        return Ok((resp.status, resp.body));
                    }
                    self.cur.store(idx, Ordering::Release);
                    if resp.status == 421 {
                        leader_hint = body_leader(&resp.body).and_then(|l| self.index_of(&l));
                    }
                    last_err = format!("status {}", resp.status);
                    if let Some(l) = leader_hint.take() {
                        next = l;
                    }
                }
                Ok(Err(e)) => {
                    last_err = e.to_string();
                }
                Err(_) => {
                    last_err = format!("endpoint {idx} timeout");
                }
            }
            if attempts.is_multiple_of(n) {
                // Brief pause between full rounds; refused connections can
                // otherwise busy-spin until the budget expires.
                let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                if rem.is_zero() {
                    return Err(last_err);
                }
                tokio::time::sleep(Duration::from_millis(20).min(rem)).await;
            }
        }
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

    pub async fn delta_ext(
        &self,
        ns: &str,
        since: u64,
        timeline: u64,
        instance: Option<&str>,
        wait_ms: u64,
    ) -> Result<DeltaExtResult, String> {
        let mut path = format!("/v1/ns/{ns}/delta?since={since}");
        if timeline != 0 {
            path.push_str(&format!("&timeline={timeline}"));
        }
        if let Some(inst) = instance {
            path.push_str(&format!("&instance={inst}"));
        }
        if wait_ms > 0 {
            path.push_str(&format!("&wait_ms={}", wait_ms.min(1000)));
        }
        let (status, bytes) = self.raw("GET", &path, None).await?;
        if status == 410 {
            let t: TooFarBehind = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            return Ok(DeltaExtResult::TooFarBehind(t));
        }
        if status != 200 {
            return Err(format!("delta status {status}"));
        }
        let v: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        let timeline = v.get("timeline").and_then(|x| x.as_u64()).unwrap_or(0);
        let delta: Delta = serde_json::from_value(v).map_err(|e| e.to_string())?;
        Ok(DeltaExtResult::Delta(DeltaExt { delta, timeline }))
    }

    pub async fn claim(
        &self,
        ns: &str,
        owner: &str,
        ttl_s: u64,
        keys: &[String],
    ) -> Result<Vec<ClaimStatus>, String> {
        self.claim_with(ns, owner, "", 0, ttl_s, keys).await
    }

    pub async fn claim_with(
        &self,
        ns: &str,
        owner: &str,
        boot_id: &str,
        est_ms: u64,
        ttl_s: u64,
        keys: &[String],
    ) -> Result<Vec<ClaimStatus>, String> {
        let body = serde_json::to_vec(&ClaimBody {
            owner,
            ttl_s,
            keys,
            boot_id,
            est_ms,
        })
        .map_err(|e| e.to_string())?;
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
        self.publish_ack(ns, owner, objs).await.map(|_| ())
    }

    pub async fn publish_ack(
        &self,
        ns: &str,
        owner: &str,
        objs: &[ObjMeta],
    ) -> Result<PublishAck, String> {
        let body = serde_json::to_vec(&PublishBody { owner, objs }).map_err(|e| e.to_string())?;
        let (status, res): (u16, PublishWire) = self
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
        Ok(PublishAck {
            published: res.published,
            skipped: res.skipped,
            seq: res.seq,
            timeline: res.timeline,
        })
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
        self.heartbeat_ext(id, req, &HeartbeatExtFields::default())
            .await
    }

    pub async fn heartbeat_ext(
        &self,
        id: &str,
        req: &HeartbeatRequest,
        ext: &HeartbeatExtFields,
    ) -> Result<HeartbeatReply, String> {
        let body = serde_json::to_vec(&HeartbeatBody {
            base: req,
            boot_id: &ext.boot_id,
            caps: &ext.caps,
            hb_seq: ext.hb_seq,
            timeline: ext.timeline,
            read_used_bytes_per_s: ext.read_used_bytes_per_s,
            read_backlog_bytes: ext.read_backlog_bytes,
            put_backlog_bytes: ext.put_backlog_bytes,
            tentative_waiters: ext.tentative_waiters,
            get_permits_held: ext.get_permits_held,
            get_permits_cap: ext.get_permits_cap,
            put_permits_held: ext.put_permits_held,
            put_permits_cap: ext.put_permits_cap,
        })
        .map_err(|e| e.to_string())?;
        let (status, bytes) = self
            .raw_bytes_timeout(
                "POST",
                &format!("/v1/instances/{id}/heartbeat"),
                Some(&body),
                self.timeout_ms.min(1000),
            )
            .await?;
        if status != 200 {
            return Err(format!("heartbeat status {status}"));
        }
        let wire: HeartbeatWire = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        Ok(HeartbeatReply {
            resp: wire.resp,
            weights_version: wire.weights_version,
            read_offer_bytes_per_s: wire.read_offer_bytes_per_s,
            read_readers: wire.read_readers,
            get_permits: wire.get_permits,
            put_permits: wire.put_permits,
            timeline: wire.timeline,
            fork_seq: wire.fork_seq,
            durable_seq: wire.durable_seq,
            leader: wire.leader,
            seg2_rows: wire.seg2_rows,
            seg2_ok: wire.seg2_ok,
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
