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

fn mono_ms() -> u64 {
    kvs3_common::clock::now_ms()
}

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

/// Typed control-plane error for claim retry classification (DP-14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KvcatError {
    Connect(String),
    Timeout(String),
    Overloaded { after_ms: Option<u64> },
    Status(u16),
    Decode(String),
    Io(String),
}

impl KvcatError {
    /// Connect failures and 4xx statuses are not worth retrying (DP-14-E2).
    pub fn is_fatal(&self) -> bool {
        match self {
            KvcatError::Connect(_) => true,
            KvcatError::Status(code) => (400..500).contains(code),
            _ => false,
        }
    }
}

impl std::fmt::Display for KvcatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            KvcatError::Connect(m) => write!(f, "connect: {m}"),
            KvcatError::Timeout(m) => write!(f, "timeout: {m}"),
            KvcatError::Overloaded { after_ms } => {
                write!(f, "overloaded (retry_after={after_ms:?})")
            }
            KvcatError::Status(c) => write!(f, "status {c}"),
            KvcatError::Decode(m) => write!(f, "decode: {m}"),
            KvcatError::Io(m) => write!(f, "io: {m}"),
        }
    }
}

impl std::error::Error for KvcatError {}

enum WireError {
    Connect(String),
    Timeout(String),
    Other(String),
}

impl WireError {
    fn message(&self) -> String {
        match self {
            WireError::Connect(m) | WireError::Timeout(m) | WireError::Other(m) => m.clone(),
        }
    }
    fn into_kvcat(self) -> KvcatError {
        match self {
            WireError::Connect(m) => KvcatError::Connect(m),
            WireError::Timeout(m) => KvcatError::Timeout(m),
            WireError::Other(m) => KvcatError::Io(m),
        }
    }
}

struct RawReply {
    status: u16,
    body: Vec<u8>,
    retry_after_ms: Option<u64>,
}

fn parse_retry_after_ms(v: &str) -> Option<u64> {
    let secs: f64 = v.trim().parse().ok()?;
    if secs.is_finite() && secs >= 0.0 {
        Some((secs * 1000.0).round() as u64)
    } else {
        None
    }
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
    last_ok_ms: AtomicU64,
    pub timeout_ms: u64,
    token: std::sync::RwLock<Option<String>>,
    token_path: Option<String>,
    instance: std::sync::RwLock<String>,
    tls: Option<std::sync::Arc<tokio_rustls::TlsConnector>>,
}

#[allow(deprecated)]
fn build_tls_connector(
    ca_path: Option<&str>,
) -> Result<std::sync::Arc<tokio_rustls::TlsConnector>, String> {
    let mut roots = rustls::RootCertStore::empty();
    match ca_path.filter(|p| !p.is_empty()) {
        Some(path) => {
            let data = std::fs::read(path).map_err(|e| format!("read CA {path}: {e}"))?;
            let mut rd = std::io::BufReader::new(&data[..]);
            let certs: Vec<_> = rustls_pemfile::certs(&mut rd)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("parse CA {path}: {e}"))?;
            if certs.is_empty() {
                return Err(format!("CA file {path} contains no certificates"));
            }
            for c in certs {
                roots
                    .add(c)
                    .map_err(|e| format!("invalid CA cert in {path}: {e}"))?;
            }
        }
        None => {
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        }
    }
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS protocol config: {e}"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(std::sync::Arc::new(tokio_rustls::TlsConnector::from(
        std::sync::Arc::new(cfg),
    )))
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
        Self::with_endpoints_tls(bases, token, timeout_ms, None)
            .expect("default TLS roots available")
    }

    pub fn with_endpoints_tls(
        bases: Vec<String>,
        token: Option<String>,
        timeout_ms: u64,
        ca_path: Option<&str>,
    ) -> Result<Self, String> {
        Self::with_endpoints_tls_token_path(bases, token, timeout_ms, ca_path, None)
    }

    pub fn with_endpoints_tls_token_path(
        bases: Vec<String>,
        token: Option<String>,
        timeout_ms: u64,
        ca_path: Option<&str>,
        token_path: Option<String>,
    ) -> Result<Self, String> {
        let mut bases: Vec<String> = bases
            .into_iter()
            .map(|b| b.trim_end_matches('/').to_string())
            .filter(|b| !b.is_empty())
            .collect();
        if bases.is_empty() {
            bases.push("http://127.0.0.1:7070".to_string());
        }
        let has_https = bases.iter().any(|b| b.starts_with("https://"));
        let tls = if has_https {
            Some(build_tls_connector(ca_path)?)
        } else {
            None
        };
        Ok(Self {
            client: HttpClient::default(),
            bases,
            cur: AtomicUsize::new(0),
            max_tl: AtomicU64::new(0),
            last_ok_ms: AtomicU64::new(mono_ms()),
            timeout_ms: timeout_ms.max(1),
            token: std::sync::RwLock::new(token),
            token_path,
            instance: std::sync::RwLock::new(String::new()),
            tls,
        })
    }

    fn read_token_file(path: &str) -> Result<String, String> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let st = std::fs::metadata(path).map_err(|e| format!("catalog_token_file: {e}"))?;
            if !st.is_file() {
                return Err("catalog_token_file must be a regular file".into());
            }
            if st.permissions().mode() & 0o777 != 0o600 {
                return Err("catalog_token_file permissions must be 0600".into());
            }
        }
        let text = std::fs::read_to_string(path).map_err(|e| format!("catalog_token_file: {e}"))?;
        let tok = text
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("")
            .to_string();
        if tok.is_empty() {
            return Err("catalog_token_file is empty".into());
        }
        Ok(tok)
    }

    /// Reload and install the current token from the catalog token file.
    /// Returns true when the effective token changed.
    fn reload_token(&self) -> bool {
        let Some(path) = self.token_path.as_deref() else {
            return false;
        };
        let Ok(new_tok) = Self::read_token_file(path) else {
            return false;
        };
        let mut guard = self.token.write().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        if guard.as_deref() == Some(new_tok.as_str()) {
            return false;
        }
        *guard = Some(new_tok);
        true
    }

    fn token_header_value(&self) -> Option<String> {
        self.token
            .read()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .clone()
    }

    async fn tls_request(
        &self,
        base: &str,
        method: &str,
        path: &str,
        headers: &BTreeMap<String, String>,
        body: Option<&[u8]>,
    ) -> Result<RawReply, WireError> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let authority = base
            .strip_prefix("https://")
            .ok_or_else(|| WireError::Other("not an https endpoint".to_string()))?;
        let host_port = authority.split('/').next().unwrap_or(authority);
        let (host, port) = if let Some(rest) = host_port.strip_prefix('[') {
            let (h, p) = rest
                .split_once(']')
                .ok_or_else(|| WireError::Other("invalid IPv6 endpoint".to_string()))?;
            let port = p
                .strip_prefix(':')
                .and_then(|x| x.parse::<u16>().ok())
                .unwrap_or(443);
            (h.to_string(), port)
        } else if let Some((h, p)) = host_port.rsplit_once(':') {
            (h.to_string(), p.parse::<u16>().unwrap_or(443))
        } else {
            (host_port.to_string(), 443)
        };
        let connector = self
            .tls
            .as_ref()
            .ok_or_else(|| WireError::Other("TLS connector not initialized".to_string()))?;
        let tcp = tokio::time::timeout(
            Duration::from_millis(300),
            tokio::net::TcpStream::connect((host.as_str(), port)),
        )
        .await
        .map_err(|_| WireError::Timeout("TLS connect timeout".to_string()))?
        .map_err(|e| WireError::Connect(format!("TLS connect: {e}")))?;
        let _ = tcp.set_nodelay(true);
        let server_name = rustls::pki_types::ServerName::try_from(host.clone())
            .map_err(|_| WireError::Other(format!("invalid TLS server name {host}")))?;
        let mut stream = tokio::time::timeout(
            Duration::from_millis(1000),
            connector.connect(server_name, tcp),
        )
        .await
        .map_err(|_| WireError::Timeout("TLS handshake timeout".to_string()))?
        .map_err(|e| WireError::Connect(format!("TLS handshake: {e}")))?;
        let mut req =
            format!("{method} {path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n");
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        if let Some(b) = body {
            req.push_str(&format!("Content-Length: {}\r\n", b.len()));
        }
        req.push_str("\r\n");
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| WireError::Other(format!("TLS write: {e}")))?;
        if let Some(b) = body {
            stream
                .write_all(b)
                .await
                .map_err(|e| WireError::Other(format!("TLS write body: {e}")))?;
        }
        stream
            .flush()
            .await
            .map_err(|e| WireError::Other(e.to_string()))?;
        let mut buf = Vec::with_capacity(8192);
        let mut tmp = [0u8; 8192];
        let max = 64 * 1024 * 1024;
        let mut expected: Option<usize> = None;
        let mut header_end: Option<usize> = None;
        let mut retry_after_ms: Option<u64> = None;
        loop {
            let n = stream
                .read(&mut tmp)
                .await
                .map_err(|e| WireError::Other(format!("TLS read: {e}")))?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if header_end.is_none() {
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = Some(p + 4);
                    let head = String::from_utf8_lossy(&buf[..p]);
                    for l in head.lines().skip(1) {
                        if let Some((k, v)) = l.split_once(':') {
                            if k.trim().eq_ignore_ascii_case("content-length") {
                                expected = v.trim().parse::<usize>().ok();
                            } else if k.trim().eq_ignore_ascii_case("retry-after") {
                                retry_after_ms = parse_retry_after_ms(v.trim());
                            }
                        }
                    }
                }
            }
            if let (Some(he), Some(cl)) = (header_end, expected) {
                if buf.len() >= he + cl {
                    break;
                }
            }
            if buf.len() > max {
                return Err(WireError::Other("TLS response too large".to_string()));
            }
        }
        let he = header_end
            .ok_or_else(|| WireError::Other("TLS response missing headers".to_string()))?;
        let head = String::from_utf8_lossy(&buf[..he]);
        let status = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse::<u16>().ok())
            .ok_or_else(|| WireError::Other("TLS response bad status".to_string()))?;
        let mut body = buf[he..].to_vec();
        if let Some(cl) = expected {
            body.truncate(cl);
        }
        Ok(RawReply {
            status,
            body,
            retry_after_ms,
        })
    }

    async fn request_one(
        &self,
        base: &str,
        method: &str,
        path: &str,
        headers: &BTreeMap<String, String>,
        body: Option<&[u8]>,
    ) -> Result<RawReply, WireError> {
        if base.starts_with("https://") {
            self.tls_request(base, method, path, headers, body).await
        } else {
            let url = format!("{base}{path}");
            let resp = match self.client.request(method, &url, headers, body).await {
                Ok(r) => r,
                Err(kvs3_common::s3::http1::HttpError::Connect(m)) => {
                    return Err(WireError::Connect(m))
                }
                Err(kvs3_common::s3::http1::HttpError::Timeout(m)) => {
                    return Err(WireError::Timeout(m))
                }
                Err(e) => return Err(WireError::Other(e.to_string())),
            };
            let retry_after_ms = resp
                .headers
                .get("retry-after")
                .and_then(|v| parse_retry_after_ms(v));
            Ok(RawReply {
                status: resp.status,
                body: resp.body,
                retry_after_ms,
            })
        }
    }

    /// AV-09: stable instance id sent as `X-KVS3-Instance` alongside Bearer.
    pub fn set_instance_id(&self, id: &str) {
        *self.instance.write().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        }) = id.to_string();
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
        self.raw_bytes_timeout_extra(method, path, body, &[], timeout_ms)
            .await
    }

    async fn request_one_auth_reload(
        &self,
        base: &str,
        method: &str,
        path: &str,
        headers: &mut BTreeMap<String, String>,
        body: Option<&[u8]>,
    ) -> Result<RawReply, WireError> {
        let r = self.request_one(base, method, path, headers, body).await?;
        if r.status == 401 && self.reload_token() {
            if let Some(tok) = self.token_header_value() {
                headers.insert("authorization".into(), format!("Bearer {tok}"));
            }
            return self.request_one(base, method, path, headers, body).await;
        }
        Ok(r)
    }

    async fn raw_bytes_timeout_extra_inner(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        extra_headers: &[(&str, &str)],
        timeout_ms: u64,
    ) -> Result<RawReply, WireError> {
        let mut headers: BTreeMap<String, String> = BTreeMap::new();
        if let Some(tok) = self.token_header_value() {
            headers.insert("authorization".into(), format!("Bearer {tok}"));
        }
        {
            let inst = self.instance.read().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            if !inst.is_empty() {
                headers.insert("x-kvs3-instance".into(), inst.clone());
            }
        }
        if body.is_some() {
            headers.insert("content-type".into(), "application/json".into());
        }
        for (k, v) in extra_headers {
            headers.insert((*k).to_string(), (*v).to_string());
        }
        let total_ms = timeout_ms.max(1);
        if self.bases.len() == 1 {
            let fut =
                self.request_one_auth_reload(&self.bases[0], method, path, &mut headers, body);
            let r = tokio::time::timeout(Duration::from_millis(total_ms), fut)
                .await
                .map_err(|_| WireError::Timeout("timeout".to_string()))??;
            self.last_ok_ms.store(mono_ms(), Ordering::Release);
            return Ok(r);
        }
        let deadline = tokio::time::Instant::now() + Duration::from_millis(total_ms);
        let n = self.bases.len();
        let mut next = self.cur.load(Ordering::Acquire) % n;
        let mut last_err = WireError::Timeout("timeout".to_string());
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
            let fut =
                self.request_one_auth_reload(&self.bases[idx], method, path, &mut headers, body);
            let res = tokio::time::timeout(attempt_timeout, fut).await;
            attempts += 1;
            match res {
                Ok(Ok(reply)) => {
                    let rotate = reply.status == 421
                        || (reply.status == 503 && retryable_503_body(&reply.body));
                    if !rotate {
                        if let Some(tl) = body_timeline(&reply.body) {
                            if tl > 0 {
                                let max = self.max_tl.load(Ordering::Acquire);
                                if tl < max {
                                    last_err = WireError::Other("stale timeline".to_string());
                                    continue;
                                }
                                self.max_tl.fetch_max(tl, Ordering::AcqRel);
                            }
                        }
                        self.cur.store(idx, Ordering::Release);
                        self.last_ok_ms.store(mono_ms(), Ordering::Release);
                        return Ok(reply);
                    }
                    self.cur.store(idx, Ordering::Release);
                    if reply.status == 421 {
                        leader_hint = body_leader(&reply.body).and_then(|l| self.index_of(&l));
                    }
                    last_err = WireError::Other(format!("status {}", reply.status));
                    if let Some(l) = leader_hint.take() {
                        next = l;
                    }
                }
                Ok(Err(e)) => {
                    last_err = e;
                }
                Err(_) => {
                    last_err = WireError::Timeout(format!("endpoint {idx} timeout"));
                }
            }
            if attempts.is_multiple_of(n) {
                // Brief pause between full rounds; refused connections can
                // otherwise busy-spin until the budget expires.
                let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                if rem.is_zero() {
                    return Err(last_err);
                }
                // AV-07: after 15 s without any valid reply, slow re-asks to
                // 1 Hz so a fleet does not stampede a recovering control plane.
                let silent_long = self.last_ok_ms.load(Ordering::Relaxed) == 0
                    || mono_ms().saturating_sub(self.last_ok_ms.load(Ordering::Relaxed)) > 15_000;
                let pause = if silent_long { 1000 } else { 20 };
                tokio::time::sleep(Duration::from_millis(pause).min(rem)).await;
            }
        }
    }

    async fn raw_bytes_timeout_extra(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        extra_headers: &[(&str, &str)],
        timeout_ms: u64,
    ) -> Result<(u16, Vec<u8>), String> {
        match self
            .raw_bytes_timeout_extra_inner(method, path, body, extra_headers, timeout_ms)
            .await
        {
            Ok(reply) => Ok((reply.status, reply.body)),
            Err(e) => Err(e.message()),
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

    /// Snapshot request with the negotiated CP-05 filter parameter. Only
    /// request ?filter=bf16 after the server echoed the bf16 capability.
    pub async fn snapshot_filter(
        &self,
        ns: &str,
        filter_bf16: bool,
    ) -> Result<DecodedSnapshot, String> {
        self.snapshot_timeout_filter(ns, self.timeout_ms, filter_bf16)
            .await
    }

    pub async fn snapshot_timeout(
        &self,
        ns: &str,
        timeout_ms: u64,
    ) -> Result<DecodedSnapshot, String> {
        self.snapshot_timeout_filter(ns, timeout_ms, false).await
    }

    pub async fn snapshot_timeout_filter(
        &self,
        ns: &str,
        timeout_ms: u64,
        filter_bf16: bool,
    ) -> Result<DecodedSnapshot, String> {
        let path = if filter_bf16 {
            format!("/v1/ns/{ns}/snapshot?filter=bf16")
        } else {
            format!("/v1/ns/{ns}/snapshot")
        };
        let (status, bytes) = self.raw_timeout("GET", &path, None, timeout_ms).await?;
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
    ) -> Result<Vec<ClaimStatus>, KvcatError> {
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
    ) -> Result<Vec<ClaimStatus>, KvcatError> {
        self.claim_with_trace(ns, owner, boot_id, est_ms, ttl_s, keys, None)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn claim_with_trace(
        &self,
        ns: &str,
        owner: &str,
        boot_id: &str,
        est_ms: u64,
        ttl_s: u64,
        keys: &[String],
        trace: Option<&str>,
    ) -> Result<Vec<ClaimStatus>, KvcatError> {
        let body = serde_json::to_vec(&ClaimBody {
            owner,
            ttl_s,
            keys,
            boot_id,
            est_ms,
        })
        .map_err(|e| KvcatError::Decode(e.to_string()))?;
        let extra: Vec<(&str, &str)> = trace.map(|t| vec![("x-kvs3-trace", t)]).unwrap_or_default();
        let reply = self
            .raw_bytes_timeout_extra_inner(
                "POST",
                &format!("/v1/ns/{ns}/claim"),
                Some(&body),
                &extra,
                self.timeout_ms,
            )
            .await
            .map_err(WireError::into_kvcat)?;
        if reply.status != 200 {
            return Err(if reply.status == 503 {
                KvcatError::Overloaded {
                    after_ms: reply.retry_after_ms,
                }
            } else {
                KvcatError::Status(reply.status)
            });
        }
        let resp: ClaimWire =
            serde_json::from_slice(&reply.body).map_err(|e| KvcatError::Decode(e.to_string()))?;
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
        let (status, bytes) = self
            .raw_bytes_timeout(
                "POST",
                &format!("/v1/ns/{ns}/register"),
                Some(&body),
                self.timeout_ms,
            )
            .await?;
        if status == 403 {
            let err = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string));
            if let Some(code) = err {
                return Err(format!("status 403 {code}"));
            }
        }
        if status == 409 {
            if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
                if let Some(code) = v.get("error").and_then(|e| e.as_str()) {
                    let resp = RegisterResponse {
                        status: code.to_string(),
                        fields: match code {
                            "duplicate_instance" => vec!["instance".to_string()],
                            "identity_mismatch" => vec!["identity".to_string()],
                            _ => Vec::new(),
                        },
                        ..Default::default()
                    };
                    return Ok((status, resp));
                }
            }
        }
        match serde_json::from_slice::<RegisterResponse>(&bytes) {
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
        let mut base = req.clone();
        base.boot_id = ext.boot_id.clone();
        base.caps = ext.caps.clone();
        base.hb_seq = ext.hb_seq;
        base.timeline = ext.timeline;
        base.read_used_bytes_per_s = ext.read_used_bytes_per_s;
        base.read_backlog_bytes = ext.read_backlog_bytes;
        base.put_backlog_bytes = ext.put_backlog_bytes;
        base.tentative_waiters = ext.tentative_waiters;
        base.get_permits_held = ext.get_permits_held;
        base.get_permits_cap = ext.get_permits_cap;
        base.put_permits_held = ext.put_permits_held;
        base.put_permits_cap = ext.put_permits_cap;
        let body = serde_json::to_vec(&base).map_err(|e| e.to_string())?;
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
