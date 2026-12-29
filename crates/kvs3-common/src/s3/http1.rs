use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use md5::{Digest, Md5};
use serde::Deserialize;
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Mutex;

use super::sigv4::{self, build_query, Credentials};
use super::{
    DeleteResult, GetIntoOutcome, GetObject, GetSpec, IntoResponse, ListEntry, ListResult,
    ObjectStore, PutObjectResult, RangeIntoResult, RangeRowTarget, RdmaHeaders, StoreError,
};
use crate::xxh3::kv_mac_hex_with_key_into;
use xxhash_rust::xxh3::Xxh3;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum HttpError {
    #[error("invalid url: {0}")]
    InvalidUrl(String),
    #[error("https is not supported by the minimal http1 client")]
    HttpsUnsupported,
    #[error("connect failed: {0}")]
    Connect(String),
    #[error("io error: {0}")]
    Io(String),
    #[error("chunked response is not supported")]
    Chunked,
    #[error("missing Content-Length in response")]
    MissingContentLength,
    #[error("short body: expected {expected}, got {got}")]
    ShortBody { expected: usize, got: usize },
    #[error("length mismatch: expected {expected}, got {got}")]
    LengthMismatch { expected: usize, got: usize },
    #[error("response too large: {0}")]
    TooLarge(usize),
    #[error("header verification failed: {0}")]
    VerifyHeader(String),
    #[error("http parse error: {0}")]
    Parse(String),
    #[error("unexpected http status: {0}")]
    HttpStatus(u16),
    #[error("timeout: {0}")]
    Timeout(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

/// Internal response used by the shared HTTP request core. On the fast path
/// (want_headers == false) headers is empty and etag is extracted directly
/// from the parsed header slices without building a BTreeMap.
struct ParsedResponse {
    status: u16,
    headers: BTreeMap<String, String>,
    etag: Option<String>,
    body: Vec<u8>,
    reusable: bool,
}

/// Internal fast response for PUT/DeleteObjects/List.
struct FastResponse {
    status: u16,
    etag: Option<String>,
    body: Vec<u8>,
}

/// Transport configuration for the minimal HTTP/1.1 client.
#[derive(Debug, Clone)]
pub struct HttpConfig {
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    pub write_timeout: Duration,
    /// Optional total timeout applied by S3Store around each HTTP attempt.
    pub total_timeout: Option<Duration>,
    pub max_idle_per_host: usize,
    pub max_hosts: usize,
    pub max_conn_age: Duration,
    pub keepalive: bool,
    pub keepalive_idle: Duration,
    pub keepalive_interval: Duration,
    pub keepalive_count: u32,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            read_timeout: Duration::from_secs(30),
            write_timeout: Duration::from_secs(30),
            total_timeout: None,
            max_idle_per_host: 8,
            max_hosts: 32,
            max_conn_age: Duration::from_secs(55),
            keepalive: true,
            keepalive_idle: Duration::from_secs(30),
            keepalive_interval: Duration::from_secs(10),
            keepalive_count: 3,
        }
    }
}

/// Maximum response body accepted by the buffered client (raw GET/HEAD/list/
/// kvcat calls). Protecting against a bogus Content-Length avoids allocating
/// up to 1 GiB on a corrupted or hostile response. Snapshots and normal API
/// responses are far below this limit.
pub const MAX_RESPONSE_BODY: usize = 64 * 1024 * 1024;

struct PooledConn {
    stream: TcpStream,
    idle_since: std::time::Instant,
}

pub struct HttpClient {
    pool: Mutex<BTreeMap<String, Vec<PooledConn>>>,
    config: HttpConfig,
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::with_config(HttpConfig::default())
    }
}

impl HttpClient {
    pub fn new(max_idle_per_host: usize) -> Self {
        Self::with_config(HttpConfig {
            max_idle_per_host,
            ..HttpConfig::default()
        })
    }

    pub fn with_config(config: HttpConfig) -> Self {
        Self {
            pool: Mutex::new(BTreeMap::new()),
            config,
        }
    }

    pub fn config(&self) -> &HttpConfig {
        &self.config
    }

    async fn pop_pooled(&self, authority: &str) -> Option<TcpStream> {
        let now = std::time::Instant::now();
        let mut pool = self.pool.lock().await;
        let mut expired = false;
        while let Some(entry) = pool.get_mut(authority) {
            match entry.pop() {
                Some(c) if now.duration_since(c.idle_since) <= self.config.max_conn_age => {
                    return Some(c.stream);
                }
                Some(_) => {
                    expired = true;
                    continue;
                }
                None => break,
            }
        }
        if expired || pool.get(authority).map(|v| v.is_empty()).unwrap_or(false) {
            pool.remove(authority);
        }
        None
    }

    async fn return_pooled(&self, authority: &str, stream: TcpStream) {
        if self.config.max_idle_per_host == 0 {
            return;
        }
        let mut pool = self.pool.lock().await;
        if !pool.contains_key(authority) && pool.len() >= self.config.max_hosts.max(1) {
            if let Some(k) = pool.keys().next().cloned() {
                pool.remove(&k);
            }
        }
        let entry = pool.entry(authority.to_string()).or_default();
        if entry.len() < self.config.max_idle_per_host {
            entry.push(PooledConn {
                stream,
                idle_since: std::time::Instant::now(),
            });
        }
    }

    async fn connect(&self, authority: &str) -> Result<TcpStream, HttpError> {
        let connect = TcpStream::connect(authority);
        let stream = tokio::time::timeout(self.config.connect_timeout, connect)
            .await
            .map_err(|_| HttpError::Connect(format!("timeout connecting to {authority}")))?
            .map_err(|e| HttpError::Connect(e.to_string()))?;
        let _ = stream.set_nodelay(true);
        apply_tcp_keepalive(&stream, &self.config);
        Ok(stream)
    }

    async fn acquire(
        &self,
        authority: &str,
        force_fresh: bool,
    ) -> Result<(TcpStream, bool), HttpError> {
        if !force_fresh {
            if let Some(s) = self.pop_pooled(authority).await {
                return Ok((s, true));
            }
        }
        Ok((self.connect(authority).await?, false))
    }

    async fn write_request(
        &self,
        stream: &mut TcpStream,
        head: &str,
        body: Option<&[u8]>,
    ) -> Result<(), HttpError> {
        write_all_timeout(stream, head.as_bytes(), self.config.write_timeout).await?;
        if let Some(b) = body {
            write_all_timeout(stream, b, self.config.write_timeout).await?;
        }
        tokio::time::timeout(self.config.write_timeout, stream.flush())
            .await
            .map_err(|_| HttpError::Timeout("write timeout".into()))?
            .map_err(|e| HttpError::Io(e.to_string()))
    }

    /// Request a URL. path_and_query is appended to scheme://authority.
    pub async fn request(
        &self,
        method: &str,
        url: &str,
        headers: &BTreeMap<String, String>,
        body: Option<&[u8]>,
    ) -> Result<RawResponse, HttpError> {
        let (authority, path, query) = parse_url(url)?;
        self.request_parts(method, &authority, &path, &query, headers, body)
            .await
    }

    async fn request_parts(
        &self,
        method: &str,
        authority: &str,
        path: &str,
        query: &str,
        headers: &BTreeMap<String, String>,
        body: Option<&[u8]>,
    ) -> Result<RawResponse, HttpError> {
        let parsed = self
            .request_parts_inner(
                method,
                authority,
                path,
                query,
                headers,
                body,
                true,
                MAX_RESPONSE_BODY,
            )
            .await?;
        Ok(RawResponse {
            status: parsed.status,
            headers: parsed.headers,
            body: parsed.body,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn request_parts_inner(
        &self,
        method: &str,
        authority: &str,
        path: &str,
        query: &str,
        headers: &BTreeMap<String, String>,
        body: Option<&[u8]>,
        want_headers: bool,
        max_body: usize,
    ) -> Result<ParsedResponse, HttpError> {
        let head = build_head(method, path, query, authority, headers, body);
        let mut last_err: Option<HttpError> = None;
        let mut force_fresh = false;
        for attempt in 0..2 {
            let (mut stream, from_pool) = self.acquire(authority, force_fresh).await?;

            let write_result = async {
                self.write_request(&mut stream, &head, body).await?;
                read_response(
                    &mut stream,
                    method == "HEAD",
                    self.config.read_timeout,
                    want_headers,
                    max_body,
                )
                .await
            }
            .await;

            match write_result {
                Ok(resp) => {
                    if resp.reusable {
                        self.return_pooled(authority, stream).await;
                    }
                    return Ok(resp);
                }
                Err(e) => {
                    if from_pool && attempt == 0 && retryable_stale_error(&e) {
                        // A kept-alive connection may have been closed by an idle
                        // timeout without Connection: close. Drop only this bad
                        // connection and retry on a fresh one.
                        force_fresh = true;
                        last_err = Some(e);
                        continue;
                    }
                    return Err(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| HttpError::Io("request failed".into())))
    }

    /// GET whose response body is streamed directly into `dst` after header
    /// verification. No full-body buffer is allocated in the hot path.
    pub async fn request_into(
        &self,
        method: &str,
        url: &str,
        headers: &BTreeMap<String, String>,
        body: Option<&[u8]>,
        spec: &GetSpec<'_>,
        dst: &mut [u8],
    ) -> Result<IntoResponse, HttpError> {
        let (authority, path, query) = parse_url(url)?;
        self.request_into_parts(method, &authority, &path, &query, headers, body, spec, dst)
            .await
    }

    /// Zero-parse variant of `request_into`: callers that already know the
    /// authority and canonical path/query skip URL formatting and parsing.
    #[allow(clippy::too_many_arguments)]
    pub async fn request_into_parts(
        &self,
        method: &str,
        authority: &str,
        path: &str,
        query: &str,
        headers: &BTreeMap<String, String>,
        body: Option<&[u8]>,
        spec: &GetSpec<'_>,
        dst: &mut [u8],
    ) -> Result<IntoResponse, HttpError> {
        self.request_into_parts_rdma(
            method, authority, path, query, headers, body, spec, dst, false,
        )
        .await
    }

    /// Like `request_into_parts`, but when `rdma_requested` is true the caller
    /// attached the RustFS NIXL request headers. The response may be a native
    /// RDMA reply, an HTTP fallback body, or an explicit RDMA decline.
    #[allow(clippy::too_many_arguments)]
    pub async fn request_into_parts_rdma(
        &self,
        method: &str,
        authority: &str,
        path: &str,
        query: &str,
        headers: &BTreeMap<String, String>,
        body: Option<&[u8]>,
        spec: &GetSpec<'_>,
        dst: &mut [u8],
        rdma_requested: bool,
    ) -> Result<IntoResponse, HttpError> {
        let head = build_head(method, path, query, authority, headers, body);
        let mut last_err: Option<HttpError> = None;
        let mut force_fresh = false;
        for attempt in 0..2 {
            let (mut stream, from_pool) = self.acquire(authority, force_fresh).await?;
            let attempt_res: Result<(IntoResponse, bool), HttpError> = async {
                self.write_request(&mut stream, &head, body).await?;
                let head_read = read_head(&mut stream, self.config.read_timeout).await?;
                perform_into(
                    &mut stream,
                    head_read,
                    spec,
                    dst,
                    self.config.read_timeout,
                    rdma_requested,
                )
                .await
            }
            .await;
            match attempt_res {
                Ok((resp, can_pool)) => {
                    if can_pool {
                        self.return_pooled(authority, stream).await;
                    }
                    return Ok(resp);
                }
                Err(e) => {
                    if from_pool && attempt == 0 && retryable_stale_error(&e) {
                        force_fresh = true;
                        last_err = Some(e);
                        continue;
                    }
                    return Err(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| HttpError::Io("request failed".into())))
    }

    /// GET a byte range and stream the response directly into caller row
    /// buffers. Accepts 206 Partial Content (validated against the requested
    /// range and Content-Range) or 200 OK from servers that ignore Range (the
    /// client skips from offset 0). Gaps between rows are discarded through a
    /// fixed small stack buffer; no full-range allocation is performed.
    #[allow(clippy::too_many_arguments)]
    pub async fn request_range_parts(
        &self,
        method: &str,
        authority: &str,
        path: &str,
        query: &str,
        headers: &BTreeMap<String, String>,
        start: u64,
        end: u64,
        rows: &mut [RangeRowTarget<'_>],
    ) -> Result<RangeIntoResult, HttpError> {
        let head = build_head(method, path, query, authority, headers, None);
        let mut last_err: Option<HttpError> = None;
        let mut force_fresh = false;
        for attempt in 0..2 {
            let (mut stream, from_pool) = self.acquire(authority, force_fresh).await?;
            let attempt_res: Result<(RangeIntoResult, bool), HttpError> = async {
                self.write_request(&mut stream, &head, None).await?;
                let head_read = read_head(&mut stream, self.config.read_timeout).await?;
                let rows_ref: &mut [RangeRowTarget<'_>] = &mut *rows;
                perform_range(
                    &mut stream,
                    head_read,
                    start,
                    end,
                    rows_ref,
                    self.config.read_timeout,
                )
                .await
            }
            .await;
            match attempt_res {
                Ok((resp, can_pool)) => {
                    if can_pool {
                        self.return_pooled(authority, stream).await;
                    }
                    return Ok(resp);
                }
                Err(e) => {
                    if from_pool && attempt == 0 && retryable_stale_error(&e) {
                        force_fresh = true;
                        last_err = Some(e);
                        continue;
                    }
                    return Err(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| HttpError::Io("request failed".into())))
    }
}

fn build_head(
    method: &str,
    path: &str,
    query: &str,
    authority: &str,
    headers: &BTreeMap<String, String>,
    body: Option<&[u8]>,
) -> String {
    let mut cap = method.len() + path.len() + query.len() + authority.len() + 64;
    for (k, v) in headers {
        cap += k.len() + v.len() + 4;
    }
    let mut head = String::with_capacity(cap);
    head.push_str(method);
    head.push(' ');
    head.push_str(path);
    if !query.is_empty() {
        head.push('?');
        head.push_str(query);
    }
    head.push_str(" HTTP/1.1\r\n");
    let mut has_host = false;
    let mut has_length = false;
    let mut has_connection = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("host") {
            has_host = true;
        } else if k.eq_ignore_ascii_case("content-length") {
            has_length = true;
        } else if k.eq_ignore_ascii_case("connection") {
            has_connection = true;
        }
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    if !has_host {
        head.push_str("Host: ");
        head.push_str(authority);
        head.push_str("\r\n");
    }
    if !has_length {
        if let Some(b) = body {
            head.push_str("Content-Length: ");
            head.push_str(&b.len().to_string());
            head.push_str("\r\n");
        }
    }
    if !has_connection {
        head.push_str("Connection: keep-alive\r\n");
    }
    head.push_str("\r\n");
    head
}

fn retryable_stale_error(e: &HttpError) -> bool {
    matches!(e, HttpError::Io(_)) || matches!(e, HttpError::ShortBody { got: 0, .. })
}

fn apply_tcp_keepalive(stream: &TcpStream, cfg: &HttpConfig) {
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let fd = stream.as_raw_fd();
        let val: libc::c_int = if cfg.keepalive { 1 } else { 0 };
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_KEEPALIVE,
                &val as *const _ as *const libc::c_void,
                std::mem::size_of_val(&val) as libc::socklen_t,
            );
            #[cfg(target_os = "linux")]
            if cfg.keepalive {
                let idle = cfg.keepalive_idle.as_secs().max(1) as libc::c_int;
                let intvl = cfg.keepalive_interval.as_secs().max(1) as libc::c_int;
                let cnt = cfg.keepalive_count.max(1) as libc::c_int;
                for (opt, v) in [
                    (libc::TCP_KEEPIDLE, idle),
                    (libc::TCP_KEEPINTVL, intvl),
                    (libc::TCP_KEEPCNT, cnt),
                ] {
                    libc::setsockopt(
                        fd,
                        libc::IPPROTO_TCP,
                        opt,
                        &v as *const _ as *const libc::c_void,
                        std::mem::size_of_val(&v) as libc::socklen_t,
                    );
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (stream, cfg);
    }
}

async fn write_all_timeout(
    stream: &mut TcpStream,
    data: &[u8],
    timeout: Duration,
) -> Result<(), HttpError> {
    tokio::time::timeout(timeout, stream.write_all(data))
        .await
        .map_err(|_| HttpError::Timeout("write timeout".into()))?
        .map_err(|e| HttpError::Io(e.to_string()))
}

async fn read_timeout(
    stream: &mut TcpStream,
    buf: &mut [u8],
    timeout: Duration,
) -> Result<usize, HttpError> {
    match tokio::time::timeout(timeout, stream.read(buf)).await {
        Ok(Ok(n)) => Ok(n),
        Ok(Err(e)) => Err(HttpError::Io(e.to_string())),
        Err(_) => Err(HttpError::Timeout("read timeout".into())),
    }
}

struct HeadRead {
    /// The single header/prefix read buffer; bytes after `body_start` are the
    /// beginning of the response body (copied directly into dst by
    /// `perform_into`, avoiding an extra prefix Vec allocation).
    buf: Vec<u8>,
    /// End of the HTTP head including the terminating CRLFCRLF.
    header_len: usize,
    body_start: usize,
}

async fn read_head(stream: &mut TcpStream, timeout: Duration) -> Result<HeadRead, HttpError> {
    let mut buf: Vec<u8> = Vec::with_capacity(8192);
    let mut tmp = [0u8; 8192];
    let header_end;
    loop {
        let n = read_timeout(stream, &mut tmp, timeout).await?;
        if n == 0 {
            return Err(HttpError::ShortBody {
                expected: 0,
                got: buf.len(),
            });
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find_header_end(&buf) {
            header_end = pos;
            break;
        }
        if buf.len() > 256 * 1024 {
            return Err(HttpError::Parse("headers too large".into()));
        }
    }
    let header_len = header_end + 4;
    let body_start = header_len.min(buf.len());
    Ok(HeadRead {
        buf,
        header_len,
        body_start,
    })
}

fn format_u64_hex16(v: u64) -> [u8; 16] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; 16];
    for (i, slot) in out.iter_mut().enumerate() {
        let shift = (15 - i) * 4;
        *slot = HEX[((v >> shift) & 0xf) as usize];
    }
    out
}

fn raw_header<'a>(headers: &'a [httparse::Header<'a>], name: &str) -> Option<&'a [u8]> {
    let mut found = None;
    for h in headers {
        if h.name.eq_ignore_ascii_case(name) {
            found = Some(h.value);
        }
    }
    found
}

fn trim_http_ws(mut b: &[u8]) -> &[u8] {
    while let Some((first, rest)) = b.split_first() {
        if first.is_ascii_whitespace() {
            b = rest;
        } else {
            break;
        }
    }
    while let Some((last, rest)) = b.split_last() {
        if last.is_ascii_whitespace() {
            b = rest;
        } else {
            break;
        }
    }
    b
}

fn raw_header_value<'a>(headers: &'a [httparse::Header<'a>], name: &str) -> Option<&'a [u8]> {
    raw_header(headers, name).map(trim_http_ws)
}

fn raw_header_str<'a>(headers: &'a [httparse::Header<'a>], name: &str) -> Option<&'a str> {
    raw_header(headers, name)
        .and_then(|v| std::str::from_utf8(v).ok())
        .map(str::trim)
}

fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle))
}

fn build_headers_map(raw: &[httparse::Header<'_>]) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    for h in raw.iter() {
        let name = h.name.to_ascii_lowercase();
        let value = String::from_utf8_lossy(h.value).trim().to_string();
        headers.insert(name, value);
    }
    headers
}

fn validate_kv_headers(
    raw: &[httparse::Header<'_>],
    spec: &GetSpec<'_>,
) -> Result<[u8; 16], HttpError> {
    if raw_header_str(raw, "x-amz-meta-kv-ns") != Some(spec.ns_id) {
        return Err(HttpError::VerifyHeader("ns".into()));
    }
    if raw_header_str(raw, "x-amz-meta-kv-key") != Some(spec.key_id) {
        return Err(HttpError::VerifyHeader("key".into()));
    }
    if raw_header_str(raw, "x-amz-meta-kv-parent") != Some(spec.parent) {
        return Err(HttpError::VerifyHeader("parent".into()));
    }
    let header_xxh3_raw = raw_header_value(raw, "x-amz-meta-kv-xxh3").unwrap_or(b"");
    if header_xxh3_raw.len() != 16 || !header_xxh3_raw.iter().all(|b| b.is_ascii_hexdigit()) {
        return Err(HttpError::VerifyHeader("xxh3".into()));
    }
    let mut header_xxh3 = [0u8; 16];
    header_xxh3.copy_from_slice(header_xxh3_raw);
    let header_xxh3_str = std::str::from_utf8(&header_xxh3).unwrap_or("");
    if let Some(derived) = spec.mac_key.as_ref() {
        let mut expected_mac = [0u8; 64];
        kv_mac_hex_with_key_into(
            derived,
            spec.ns_id,
            spec.key_id,
            header_xxh3_str,
            &mut expected_mac,
        );
        if raw_header_value(raw, "x-amz-meta-kv-mac") != Some(&expected_mac[..]) {
            return Err(HttpError::VerifyHeader("mac".into()));
        }
    } else if let Some(provided) = raw_header_value(raw, "x-amz-meta-kv-mac") {
        if provided.is_empty() {
            return Err(HttpError::VerifyHeader("mac".into()));
        }
    }
    Ok(header_xxh3)
}

fn headers_request_close(raw: &[httparse::Header<'_>]) -> bool {
    raw_header_value(raw, "connection")
        .map(|v| contains_ascii_ci(v, b"close"))
        .unwrap_or(false)
}

enum HeadAction {
    Error {
        status: u16,
        headers: BTreeMap<String, String>,
        content_length: Option<usize>,
        rdma_declined: bool,
    },
    Ok {
        status: u16,
        close: bool,
        content_length: usize,
        header_xxh3: [u8; 16],
        rdma_fallback: bool,
    },
    RdmaOk {
        close: bool,
        bytes_read: usize,
        xxh3: String,
    },
}

async fn perform_into(
    stream: &mut TcpStream,
    head: HeadRead,
    spec: &GetSpec<'_>,
    dst: &mut [u8],
    timeout: Duration,
    rdma_requested: bool,
) -> Result<(IntoResponse, bool), HttpError> {
    let HeadRead {
        buf,
        header_len,
        body_start,
    } = head;
    // Parse the head once directly from the read buffer and validate using
    // borrowed header slices; the 200 success path builds no BTreeMap.
    let action = {
        let mut header_storage = [httparse::EMPTY_HEADER; 128];
        let mut parsed = httparse::Response::new(&mut header_storage);
        let status = match parsed.parse(&buf[..header_len]) {
            Ok(httparse::Status::Complete(_)) => parsed.code.unwrap_or(0),
            Ok(httparse::Status::Partial) => {
                return Err(HttpError::Parse("partial response".into()))
            }
            Err(e) => return Err(HttpError::Parse(e.to_string())),
        };
        let raw = parsed.headers;
        if let Some(te) = raw_header_value(raw, "transfer-encoding") {
            if contains_ascii_ci(te, b"chunked") {
                return Err(HttpError::Chunked);
            }
        }
        let rdma_reply_raw = raw_header_value(raw, "x-amz-rdma-reply");
        let rdma_reply: Option<u16> = match rdma_reply_raw {
            Some(v) => {
                let parsed_code = std::str::from_utf8(v)
                    .ok()
                    .and_then(|s| s.trim().parse::<u16>().ok());
                match parsed_code {
                    Some(code) => Some(code),
                    None => {
                        if rdma_requested {
                            return Err(HttpError::Parse("invalid x-amz-rdma-reply header".into()));
                        }
                        None
                    }
                }
            }
            None => None,
        };
        if status != 200 {
            let headers = build_headers_map(raw);
            let content_length = headers
                .get("content-length")
                .and_then(|v| v.parse::<usize>().ok());
            let rdma_declined = rdma_requested && rdma_reply_raw.is_some();
            HeadAction::Error {
                status,
                headers,
                content_length,
                rdma_declined,
            }
        } else if rdma_requested && rdma_reply.is_some() {
            let reply = rdma_reply.unwrap_or(0);
            if reply == 200 || reply == 206 {
                if let Some(cl) = raw_header_str(raw, "content-length") {
                    if cl.parse::<usize>() != Ok(0) {
                        return Err(HttpError::Parse("rdma reply must not carry a body".into()));
                    }
                }
                let expected = spec.expected_len;
                if expected > 0 {
                    let bt = raw_header_str(raw, "x-amz-rdma-bytes-transferred")
                        .and_then(|s| s.parse::<usize>().ok());
                    if bt != Some(expected) {
                        return Err(HttpError::VerifyHeader("len".into()));
                    }
                } else if let Some(bt) = raw_header_str(raw, "x-amz-rdma-bytes-transferred") {
                    if bt.parse::<usize>().ok() != Some(0) {
                        return Err(HttpError::VerifyHeader("len".into()));
                    }
                }
                let header_xxh3 = validate_kv_headers(raw, spec)?;
                if dst.len() < expected {
                    return Err(HttpError::LengthMismatch {
                        expected,
                        got: dst.len(),
                    });
                }
                let digest_buf = format_u64_hex16(xxhash_rust::xxh3::xxh3_64(&dst[..expected]));
                if !header_xxh3.eq_ignore_ascii_case(&digest_buf) {
                    return Err(HttpError::VerifyHeader("xxh3".into()));
                }
                let close = headers_request_close(raw);
                let xxh3 = String::from_utf8(digest_buf.to_vec()).unwrap_or_default();
                HeadAction::RdmaOk {
                    close,
                    bytes_read: expected,
                    xxh3,
                }
            } else {
                let headers = build_headers_map(raw);
                let content_length = headers
                    .get("content-length")
                    .and_then(|v| v.parse::<usize>().ok());
                HeadAction::Error {
                    status,
                    headers,
                    content_length,
                    rdma_declined: true,
                }
            }
        } else {
            let content_length = raw_header_str(raw, "content-length")
                .and_then(|v| v.parse::<usize>().ok())
                .ok_or(HttpError::MissingContentLength)?;
            if content_length != spec.expected_len {
                return Err(HttpError::LengthMismatch {
                    expected: spec.expected_len,
                    got: content_length,
                });
            }
            let header_xxh3 = validate_kv_headers(raw, spec)?;
            let close = headers_request_close(raw);
            HeadAction::Ok {
                status,
                close,
                content_length,
                header_xxh3,
                rdma_fallback: rdma_requested,
            }
        }
    };
    match action {
        HeadAction::Error {
            status,
            headers,
            content_length,
            rdma_declined,
        } => {
            let mut error_body = Vec::new();
            let prefix = &buf[body_start..];
            let take = prefix.len().min(64 * 1024);
            error_body.extend_from_slice(&prefix[..take]);
            if error_body.len() < 64 * 1024 {
                if let Some(cl) = content_length {
                    let want = cl.min(64 * 1024);
                    let mut remaining = want.saturating_sub(error_body.len());
                    let mut tmp = [0u8; 8192];
                    while remaining > 0 {
                        let limit = remaining.min(tmp.len());
                        let n = read_timeout(stream, &mut tmp[..limit], timeout).await?;
                        if n == 0 {
                            break;
                        }
                        error_body.extend_from_slice(&tmp[..n]);
                        remaining -= n;
                    }
                }
            }
            let resp = IntoResponse {
                status,
                headers,
                error_body,
                bytes_read: 0,
                xxh3: String::new(),
                rdma: false,
                rdma_fallback: false,
                rdma_declined,
            };
            Ok((resp, false))
        }
        HeadAction::RdmaOk {
            close,
            bytes_read,
            xxh3,
        } => {
            let resp = IntoResponse {
                status: 200,
                headers: BTreeMap::new(),
                error_body: Vec::new(),
                bytes_read,
                xxh3,
                rdma: true,
                rdma_fallback: false,
                rdma_declined: false,
            };
            Ok((resp, !close))
        }
        HeadAction::Ok {
            status,
            close,
            content_length,
            header_xxh3,
            rdma_fallback,
        } => {
            let prefix = &buf[body_start..];
            if prefix.len() > content_length || dst.len() < content_length {
                return Err(HttpError::LengthMismatch {
                    expected: content_length,
                    got: prefix.len(),
                });
            }
            let mut hasher = Xxh3::new();
            let prefix_len = prefix.len();
            dst[..prefix_len].copy_from_slice(prefix);
            hasher.update(&dst[..prefix_len]);
            let mut filled = prefix_len;
            while filled < content_length {
                let limit = (content_length - filled).min(1 << 20);
                let n = read_timeout(stream, &mut dst[filled..filled + limit], timeout).await?;
                if n == 0 {
                    return Err(HttpError::ShortBody {
                        expected: content_length,
                        got: filled,
                    });
                }
                hasher.update(&dst[filled..filled + n]);
                filled += n;
            }
            let digest_buf = format_u64_hex16(hasher.digest());
            if !header_xxh3.eq_ignore_ascii_case(&digest_buf) {
                return Err(HttpError::VerifyHeader("xxh3".into()));
            }
            let xxh3 = String::from_utf8(digest_buf.to_vec()).unwrap_or_default();
            let resp = IntoResponse {
                status,
                headers: BTreeMap::new(),
                error_body: Vec::new(),
                bytes_read: filled,
                xxh3,
                rdma: false,
                rdma_fallback,
                rdma_declined: false,
            };
            // A successful response can be pooled only when the server did not
            // request Connection: close.
            Ok((resp, !close))
        }
    }
}

struct RangeBody<'a> {
    stream: &'a mut TcpStream,
    prefix: &'a [u8],
    prefix_pos: usize,
    remaining: usize,
    expected: usize,
    got: usize,
    timeout: Duration,
}

impl<'a> RangeBody<'a> {
    async fn read_into(&mut self, dst: &mut [u8]) -> Result<(), HttpError> {
        let mut w = 0usize;
        while w < dst.len() {
            if self.prefix_pos < self.prefix.len() {
                let avail = self.prefix.len() - self.prefix_pos;
                let take = avail.min(dst.len() - w);
                dst[w..w + take]
                    .copy_from_slice(&self.prefix[self.prefix_pos..self.prefix_pos + take]);
                self.prefix_pos += take;
                w += take;
                self.got += take;
                self.remaining = self.remaining.saturating_sub(take);
                continue;
            }
            if self.remaining == 0 {
                return Err(HttpError::ShortBody {
                    expected: self.expected,
                    got: self.got,
                });
            }
            let want = (dst.len() - w).min(self.remaining);
            let n = read_timeout(self.stream, &mut dst[w..w + want], self.timeout).await?;
            if n == 0 {
                return Err(HttpError::ShortBody {
                    expected: self.expected,
                    got: self.got,
                });
            }
            w += n;
            self.got += n;
            self.remaining -= n;
        }
        Ok(())
    }

    async fn discard(&mut self, mut n: usize) -> Result<(), HttpError> {
        let mut tmp = [0u8; 8192];
        while n > 0 {
            let take = n.min(tmp.len());
            self.read_into(&mut tmp[..take]).await?;
            n -= take;
        }
        Ok(())
    }
}

fn parse_content_range(v: &str) -> Option<(u64, u64, Option<u64>)> {
    let rest = v.trim().strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let total_t = total.trim();
    let total = if total_t == "*" {
        None
    } else {
        Some(total_t.parse::<u64>().ok()?)
    };
    let (a, b) = range.trim().split_once('-')?;
    let a = a.trim().parse::<u64>().ok()?;
    let b = b.trim().parse::<u64>().ok()?;
    Some((a, b, total))
}

async fn perform_range(
    stream: &mut TcpStream,
    head: HeadRead,
    req_start: u64,
    req_end: u64,
    rows: &mut [RangeRowTarget<'_>],
    timeout: Duration,
) -> Result<(RangeIntoResult, bool), HttpError> {
    let HeadRead {
        buf,
        header_len,
        body_start,
    } = head;
    let (status, close, content_length, content_range) = {
        let mut header_storage = [httparse::EMPTY_HEADER; 128];
        let mut parsed = httparse::Response::new(&mut header_storage);
        let status = match parsed.parse(&buf[..header_len]) {
            Ok(httparse::Status::Complete(_)) => parsed.code.unwrap_or(0),
            Ok(httparse::Status::Partial) => {
                return Err(HttpError::Parse("partial response".into()))
            }
            Err(e) => return Err(HttpError::Parse(e.to_string())),
        };
        let raw = parsed.headers;
        if let Some(te) = raw_header_value(raw, "transfer-encoding") {
            if contains_ascii_ci(te, b"chunked") {
                return Err(HttpError::Chunked);
            }
        }
        let close = headers_request_close(raw);
        let content_length =
            raw_header_str(raw, "content-length").and_then(|v| v.parse::<usize>().ok());
        let content_range = raw_header_str(raw, "content-range").map(|s| s.trim().to_string());
        (status, close, content_length, content_range)
    };
    if status != 200 && status != 206 {
        return Err(HttpError::HttpStatus(status));
    }
    let Some(cl) = content_length else {
        return Err(HttpError::MissingContentLength);
    };
    let (range_ignored, stream_origin) = if status == 206 {
        let cr = content_range.ok_or_else(|| HttpError::VerifyHeader("content-range".into()))?;
        let (cs, ce, total) = parse_content_range(&cr)
            .ok_or_else(|| HttpError::VerifyHeader("content-range".into()))?;
        let total = total.ok_or_else(|| HttpError::VerifyHeader("content-range".into()))?;
        if cs != req_start || ce != req_end || total <= req_end {
            return Err(HttpError::VerifyHeader("content-range".into()));
        }
        let want = req_end
            .checked_sub(req_start)
            .and_then(|d| d.checked_add(1))
            .ok_or_else(|| HttpError::Parse("range length overflow".into()))?;
        if cl as u64 != want {
            return Err(HttpError::LengthMismatch {
                expected: want as usize,
                got: cl,
            });
        }
        (false, req_start)
    } else {
        // 200 OK: server ignored Range and returned the full object from 0.
        for row in rows.iter() {
            let len = row.dst.len() as u64;
            let row_end = row
                .abs_off
                .checked_add(len)
                .ok_or_else(|| HttpError::Parse("row offset overflow".into()))?;
            if row_end > cl as u64 {
                return Err(HttpError::LengthMismatch {
                    expected: row_end as usize,
                    got: cl,
                });
            }
        }
        (true, 0u64)
    };
    let body_prefix_raw = &buf[body_start..];
    let extra_bytes = body_prefix_raw.len() > cl;
    let usable_prefix = &body_prefix_raw[..body_prefix_raw.len().min(cl)];
    let mut reader = RangeBody {
        stream,
        prefix: usable_prefix,
        prefix_pos: 0,
        remaining: cl,
        expected: cl,
        got: 0,
        timeout,
    };
    let mut row_xxh3 = Vec::with_capacity(rows.len());
    let mut row_bytes = Vec::with_capacity(rows.len());
    let mut pos = stream_origin;
    for row in rows.iter_mut() {
        let len = row.dst.len() as u64;
        if row.abs_off < pos {
            return Err(HttpError::Parse("overlapping range rows".into()));
        }
        let gap = row.abs_off - pos;
        if gap > 0 {
            let gap =
                usize::try_from(gap).map_err(|_| HttpError::Parse("range gap too large".into()))?;
            reader.discard(gap).await?;
        }
        reader.read_into(row.dst).await?;
        row_bytes.push(row.dst.len());
        row_xxh3.push(format!("{:016x}", xxhash_rust::xxh3::xxh3_64(row.dst)));
        pos = row.abs_off + len;
    }
    if reader.remaining > 0 {
        let rest = reader.remaining;
        reader.discard(rest).await?;
    }
    let can_pool = !close && !extra_bytes;
    Ok((
        RangeIntoResult {
            status,
            bytes_read: cl as u64,
            row_xxh3,
            row_bytes,
            range_ignored,
        },
        can_pool,
    ))
}

pub fn parse_url(url: &str) -> Result<(String, String, String), HttpError> {
    let rest = if let Some(r) = url.strip_prefix("http://") {
        r
    } else if url.starts_with("https://") {
        return Err(HttpError::HttpsUnsupported);
    } else {
        return Err(HttpError::InvalidUrl(url.to_string()));
    };
    let (authority, path_query) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return Err(HttpError::InvalidUrl(url.to_string()));
    }
    let (path, query) = match path_query.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (path_query.to_string(), String::new()),
    };
    Ok((authority.to_string(), path, query))
}

async fn read_response(
    stream: &mut TcpStream,
    is_head: bool,
    timeout: Duration,
    want_headers: bool,
    max_body: usize,
) -> Result<ParsedResponse, HttpError> {
    let mut buf: Vec<u8> = Vec::with_capacity(8192);
    let mut tmp = [0u8; 8192];
    let header_end;
    loop {
        let n = read_timeout(stream, &mut tmp, timeout).await?;
        if n == 0 {
            return Err(HttpError::ShortBody {
                expected: 0,
                got: buf.len(),
            });
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find_header_end(&buf) {
            header_end = pos;
            break;
        }
        if buf.len() > 256 * 1024 {
            return Err(HttpError::Parse("headers too large".into()));
        }
    }
    let header_len = header_end + 4;
    let (status, headers, etag, content_length, reusable) = {
        let mut header_storage = [httparse::EMPTY_HEADER; 128];
        let mut parsed = httparse::Response::new(&mut header_storage);
        let status = match parsed.parse(&buf[..header_len]) {
            Ok(httparse::Status::Complete(_)) => parsed.code.unwrap_or(0),
            Ok(httparse::Status::Partial) => {
                return Err(HttpError::Parse("partial response".into()))
            }
            Err(e) => return Err(HttpError::Parse(e.to_string())),
        };
        let raw = parsed.headers;
        let te = raw_header_value(raw, "transfer-encoding");
        if let Some(te) = te {
            if contains_ascii_ci(te, b"chunked") {
                return Err(HttpError::Chunked);
            }
        }
        let content_length =
            raw_header_str(raw, "content-length").and_then(|v| v.parse::<usize>().ok());
        let close = raw_header_value(raw, "connection")
            .map(|v| contains_ascii_ci(v, b"close"))
            .unwrap_or(false);
        // Any Transfer-Encoding header disables pooling (matching the old
        // resp.headers.contains_key("transfer-encoding") check).
        let reusable = !close && te.is_none();
        let mut headers = BTreeMap::new();
        let mut etag = None;
        if want_headers {
            headers = build_headers_map(raw);
        } else if let Some(v) = raw_header_value(raw, "etag") {
            etag = Some(String::from_utf8_lossy(v).trim().to_string());
        }
        (status, headers, etag, content_length, reusable)
    };
    let no_body = is_head || (100..200).contains(&status) || status == 204 || status == 304;
    let mut body = Vec::new();
    if no_body {
        return Ok(ParsedResponse {
            status,
            headers,
            etag,
            body,
            reusable,
        });
    }
    let Some(expected) = content_length else {
        return Err(HttpError::MissingContentLength);
    };
    if expected > max_body {
        return Err(HttpError::TooLarge(expected));
    }
    let body_start = header_len;
    let have = buf.len().saturating_sub(body_start);
    body = Vec::with_capacity(expected);
    if have >= expected {
        body.extend_from_slice(&buf[body_start..body_start + expected]);
    } else {
        body.extend_from_slice(&buf[body_start..]);
        let filled = body.len();
        body.resize(expected, 0);
        let mut got = filled;
        while got < expected {
            let n = read_timeout(stream, &mut body[got..], timeout).await?;
            if n == 0 {
                return Err(HttpError::ShortBody { expected, got });
            }
            got += n;
        }
    }
    Ok(ParsedResponse {
        status,
        headers,
        etag,
        body,
        reusable,
    })
}

fn parse_delete_result(
    body: &[u8],
    deleted: &mut Vec<String>,
    errors: &mut Vec<super::DeleteError>,
) {
    use quick_xml::events::Event;
    use quick_xml::Reader;
    let mut reader = Reader::from_reader(body);
    let mut buf = Vec::new();
    let mut section = String::new();
    let mut field = String::new();
    let mut key = String::new();
    let mut code = String::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let full = String::from_utf8_lossy(e.name().as_ref()).to_string();
                let name = full.rsplit(':').next().unwrap_or(&full).to_string();
                if name == "Deleted" || name == "Error" {
                    section = name;
                    field.clear();
                    key.clear();
                    code.clear();
                } else if !section.is_empty() {
                    field = name;
                }
            }
            Ok(Event::Text(e)) => {
                if !section.is_empty() && !field.is_empty() {
                    let text = e
                        .unescape()
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| String::from_utf8_lossy(e.as_ref()).to_string());
                    match field.as_str() {
                        "Key" => key.push_str(&text),
                        "Code" => code.push_str(&text),
                        _ => {}
                    }
                }
            }
            Ok(Event::End(e)) => {
                let full = String::from_utf8_lossy(e.name().as_ref()).to_string();
                let name = full.rsplit(':').next().unwrap_or(&full).to_string();
                if name == section {
                    if name == "Deleted" && !key.is_empty() {
                        deleted.push(key.clone());
                    } else if name == "Error" && !key.is_empty() {
                        errors.push(super::DeleteError {
                            key: key.clone(),
                            code: code.clone(),
                        });
                    }
                    section.clear();
                    field.clear();
                    key.clear();
                    code.clear();
                } else if name == field {
                    field.clear();
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

async fn await_http<F, T>(timeout: Option<Duration>, fut: F) -> Result<T, StoreError>
where
    F: std::future::Future<Output = Result<T, HttpError>>,
{
    match timeout {
        Some(t) => match tokio::time::timeout(t, fut).await {
            Ok(r) => r.map_err(http_err_to_store),
            Err(_) => Err(StoreError::Timeout(format!(
                "request timeout after {}ms",
                t.as_millis()
            ))),
        },
        None => fut.await.map_err(http_err_to_store),
    }
}

fn http_err_to_store(e: HttpError) -> StoreError {
    match e {
        HttpError::Chunked => StoreError::Chunked,
        HttpError::MissingContentLength => StoreError::MissingContentLength,
        HttpError::ShortBody { expected, got } => StoreError::ShortBody { expected, got },
        HttpError::LengthMismatch { expected, got } => StoreError::LengthMismatch { expected, got },
        HttpError::TooLarge(n) => StoreError::TooLarge(n),
        HttpError::VerifyHeader(r) => StoreError::VerifyHeader(r),
        HttpError::Parse(s) => StoreError::Parse(s),
        HttpError::Timeout(s) => StoreError::Timeout(s),
        HttpError::HttpStatus(status) => StoreError::Status {
            status,
            code: String::new(),
        },
        other => StoreError::Http(other.to_string()),
    }
}

fn classify_rdma_outcome(
    res: Result<IntoResponse, StoreError>,
    rdma_attempted: bool,
) -> GetIntoOutcome {
    match res {
        Ok(resp) => {
            let uncertain = rdma_attempted && resp.status >= 500 && !resp.rdma_declined;
            let rdma_fallback = resp.rdma_fallback || resp.rdma_declined;
            GetIntoOutcome {
                result: Ok(resp),
                uncertain,
                rdma_attempted,
                rdma_fallback,
            }
        }
        Err(store) => {
            // A completed RDMA reply that failed metadata/xxh3/length checks is
            // a corrupt object, not an uncertain in-flight native transfer.
            let uncertain = rdma_attempted
                && !matches!(
                    store,
                    StoreError::VerifyHeader(_) | StoreError::LengthMismatch { .. }
                );
            GetIntoOutcome {
                result: Err(store),
                uncertain,
                rdma_attempted,
                rdma_fallback: false,
            }
        }
    }
}

#[derive(Debug, Deserialize, Default)]
struct XmlList {
    #[serde(rename = "Contents", default)]
    contents: Vec<XmlContent>,
    #[serde(rename = "NextContinuationToken", default)]
    next_token: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct XmlContent {
    #[serde(rename = "Key", default)]
    key: String,
    #[serde(rename = "Size", default)]
    size: Option<u64>,
    #[serde(rename = "ETag", default)]
    etag: Option<String>,
    #[serde(rename = "LastModified", default)]
    last_modified: Option<String>,
}

/// Parse an ISO-8601 UTC timestamp such as `2024-01-02T03:04:05.000Z` into
/// milliseconds since the Unix epoch.
fn parse_last_modified_ms(s: &str) -> Option<u64> {
    let s = s.trim();
    let (date, rest) = s.split_once('T')?;
    let mut dp = date.split('-');
    let y: i64 = dp.next()?.parse().ok()?;
    let mo: i64 = dp.next()?.parse().ok()?;
    let d: i64 = dp.next()?.parse().ok()?;
    let rest = rest.trim_end_matches('Z');
    let (hms, frac) = match rest.split_once('.') {
        Some((a, b)) => (a, b),
        None => (rest, ""),
    };
    let mut tp = hms.split(':');
    let h: i64 = tp.next()?.parse().ok()?;
    let mi: i64 = tp.next()?.parse().ok()?;
    let se: i64 = tp.next()?.parse().ok()?;
    let millis: i64 = if frac.is_empty() {
        0
    } else {
        let mut f = frac.as_bytes().to_vec();
        f.truncate(3);
        while f.len() < 3 {
            f.push(b'0');
        }
        std::str::from_utf8(&f).ok()?.parse().ok()?
    };
    // Days from civil algorithm (Howard Hinnant).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let secs = days * 86400 + h * 3600 + mi * 60 + se;
    if secs < 0 {
        return None;
    }
    Some(secs as u64 * 1000 + millis as u64)
}

/// S3 client over the minimal HTTP/1.1 transport with SigV4 signing.
pub struct S3Store {
    client: Arc<HttpClient>,
    endpoints: Vec<String>,
    region: String,
    creds: Credentials,
    rr: AtomicUsize,
    request_timeout: Option<Duration>,
    /// Cached SigV4 signing key for the current amz date (credentials are
    /// immutable per S3Store instance; credential reload builds a new store).
    sign_key_cache: std::sync::Mutex<Option<(String, [u8; 32])>>,
}

impl S3Store {
    pub fn new(
        endpoints: Vec<String>,
        _bucket: impl Into<String>,
        region: impl Into<String>,
        creds: Credentials,
    ) -> Self {
        Self::with_http_config(endpoints, _bucket, region, creds, HttpConfig::default())
    }

    /// Construct with explicit transport timeouts, keepalive and pool limits.
    pub fn with_http_config(
        endpoints: Vec<String>,
        _bucket: impl Into<String>,
        region: impl Into<String>,
        creds: Credentials,
        config: HttpConfig,
    ) -> Self {
        let request_timeout = config.total_timeout;
        Self {
            client: Arc::new(HttpClient::with_config(config)),
            endpoints,
            region: region.into(),
            creds,
            rr: AtomicUsize::new(0),
            request_timeout,
            sign_key_cache: std::sync::Mutex::new(None),
        }
    }

    fn cached_sign_key(&self, date: &str, service: &str) -> [u8; 32] {
        let mut cache = self.sign_key_cache.lock().unwrap();
        if let Some((cached_date, key)) = cache.as_ref() {
            if cached_date == date {
                return *key;
            }
        }
        let key =
            sigv4::signing_key_array(&self.creds.secret_access_key, date, &self.region, service);
        *cache = Some((date.to_string(), key));
        key
    }

    pub fn http_config(&self) -> &HttpConfig {
        self.client.config()
    }

    fn endpoint(&self) -> &str {
        let n = self.endpoints.len();
        let i = self.rr.fetch_add(1, Ordering::Relaxed) % n;
        self.endpoints[i].trim_end_matches('/')
    }

    fn signed_headers(
        &self,
        method: &str,
        raw_path: &str,
        query: &str,
        endpoint: &str,
        mut headers: BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        let authority = endpoint.strip_prefix("http://").unwrap_or(endpoint);
        if !headers.contains_key("host") {
            headers.insert("host".to_string(), authority.to_string());
        }
        let amz = sigv4::amz_date_now();
        let key = self.cached_sign_key(&amz[..8], "s3");
        sigv4::sign_request_with_key(
            method,
            raw_path,
            query,
            &mut headers,
            "UNSIGNED-PAYLOAD",
            &self.creds,
            &self.region,
            "s3",
            &amz,
            &key,
        );
        headers
    }

    async fn send_raw(
        &self,
        method: &str,
        raw_path: &str,
        query: &str,
        extra: BTreeMap<String, String>,
        body: Option<&[u8]>,
        want_headers: bool,
    ) -> Result<ParsedResponse, StoreError> {
        self.send_raw_opts(
            method,
            raw_path,
            query,
            extra,
            body,
            want_headers,
            MAX_RESPONSE_BODY,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_raw_opts(
        &self,
        method: &str,
        raw_path: &str,
        query: &str,
        extra: BTreeMap<String, String>,
        body: Option<&[u8]>,
        want_headers: bool,
        max_body: usize,
        timeout: Option<Duration>,
    ) -> Result<ParsedResponse, StoreError> {
        let encoded = sigv4::canonical_uri(raw_path);
        let mut last_err = None;
        let attempts = self.endpoints.len();
        let mut extra = Some(extra);
        for attempt in 0..attempts {
            let endpoint = self.endpoint();
            let authority = endpoint.strip_prefix("http://").unwrap_or(endpoint);
            let extra_i = if attempt + 1 == attempts {
                extra.take().unwrap_or_default()
            } else {
                extra.clone().unwrap_or_default()
            };
            let headers = self.signed_headers(method, raw_path, query, endpoint, extra_i);
            let fut = self.client.request_parts_inner(
                method,
                authority,
                &encoded,
                query,
                &headers,
                body,
                want_headers,
                max_body,
            );
            let res = await_http(timeout.or(self.request_timeout), fut).await;
            match res {
                Ok(resp) => return Ok(resp),
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap_or_else(|| StoreError::Http("no endpoint".into())))
    }

    async fn call(
        &self,
        method: &str,
        bucket: &str,
        key: &str,
        query: &str,
        extra: BTreeMap<String, String>,
        body: Option<&[u8]>,
    ) -> Result<RawResponse, StoreError> {
        let raw_path = format!("/{bucket}/{key}");
        let parsed = self
            .send_raw(method, &raw_path, query, extra, body, true)
            .await?;
        Ok(RawResponse {
            status: parsed.status,
            headers: parsed.headers,
            body: parsed.body,
        })
    }

    async fn call_fast(
        &self,
        method: &str,
        bucket: &str,
        key: &str,
        query: &str,
        extra: BTreeMap<String, String>,
        body: Option<&[u8]>,
    ) -> Result<FastResponse, StoreError> {
        let raw_path = format!("/{bucket}/{key}");
        let parsed = self
            .send_raw(method, &raw_path, query, extra, body, false)
            .await?;
        Ok(FastResponse {
            status: parsed.status,
            etag: parsed.etag,
            body: parsed.body,
        })
    }

    async fn call_bucket_fast(
        &self,
        method: &str,
        bucket: &str,
        query: &str,
        extra: BTreeMap<String, String>,
        body: Option<&[u8]>,
    ) -> Result<FastResponse, StoreError> {
        let raw_path = format!("/{bucket}");
        let parsed = self
            .send_raw(method, &raw_path, query, extra, body, false)
            .await?;
        Ok(FastResponse {
            status: parsed.status,
            etag: parsed.etag,
            body: parsed.body,
        })
    }

    /// Direct-to-slot GET with header pre-validation and streaming xxh3.
    pub async fn get_into(
        &self,
        bucket: &str,
        key: &str,
        spec: &GetSpec<'_>,
        dst: &mut [u8],
    ) -> Result<IntoResponse, StoreError> {
        self.get_into_rdma(bucket, key, spec, dst, None)
            .await
            .result
    }

    /// Direct-to-slot GET that optionally attaches the RustFS NIXL RDMA
    /// request headers (signed with SigV4). A server may write the row
    /// directly into `dst` (empty HTTP body + x-amz-rdma-reply), fall back to
    /// an ordinary HTTP body, or explicitly decline so the caller can retry
    /// plain HTTP. Errors after RDMA headers were sent are reported as
    /// `uncertain` so the caller can defer slot reuse.
    pub async fn get_into_rdma(
        &self,
        bucket: &str,
        key: &str,
        spec: &GetSpec<'_>,
        dst: &mut [u8],
        rdma: Option<&RdmaHeaders>,
    ) -> GetIntoOutcome {
        let raw_path = format!("/{bucket}/{key}");
        let encoded = sigv4::canonical_uri(&raw_path);
        let mut last_outcome: Option<GetIntoOutcome> = None;
        let attempts = self.endpoints.len();
        for _ in 0..attempts {
            let endpoint = self.endpoint();
            let mut extra = BTreeMap::new();
            if let Some(h) = rdma {
                extra.insert("x-rustfs-nixl-agent".to_string(), h.agent.clone());
                extra.insert("x-rustfs-nixl-metadata".to_string(), h.metadata.clone());
                extra.insert("x-rustfs-nixl-buffer".to_string(), h.buffer.clone());
            }
            let headers = self.signed_headers("GET", &raw_path, "", endpoint, extra);
            let authority = endpoint.strip_prefix("http://").unwrap_or(endpoint);
            let fut = self.client.request_into_parts_rdma(
                "GET",
                authority,
                &encoded,
                "",
                &headers,
                None,
                spec,
                dst,
                rdma.is_some(),
            );
            let res = await_http(self.request_timeout, fut).await;
            let outcome = classify_rdma_outcome(res, rdma.is_some());
            if outcome.uncertain {
                // A native transfer may still land in dst; do not fail over to
                // another endpoint and overwrite a racing slot.
                return outcome;
            }
            if outcome.result.is_ok() {
                return outcome;
            }
            last_outcome = Some(outcome);
        }
        last_outcome.unwrap_or_else(|| GetIntoOutcome {
            result: Err(StoreError::Http("no endpoint".into())),
            uncertain: false,
            rdma_attempted: rdma.is_some(),
            rdma_fallback: false,
        })
    }

    /// Ranged GET streaming into multiple caller row buffers. Sends
    /// `Range: bytes={start}-{end}` (signed with SigV4) and accepts either
    /// 206 Partial Content (validated against Content-Range) or 200 OK from a
    /// server that ignores Range (client streams/skips from offset 0 and sets
    /// `range_ignored`). Rows must be sorted, non-overlapping and inside
    /// [start, end]; gaps are discarded with a fixed small buffer. Returns
    /// per-row xxh3 digests for engine-side verification. The timeout bounds
    /// each endpoint attempt.
    pub async fn get_range_into(
        &self,
        bucket: &str,
        key: &str,
        start: u64,
        end: u64,
        mut rows: Vec<RangeRowTarget<'_>>,
        timeout: Duration,
    ) -> Result<RangeIntoResult, StoreError> {
        if rows.is_empty() {
            return Err(StoreError::Http(
                "range get requires at least one row".into(),
            ));
        }
        if start > end {
            return Err(StoreError::Http(format!("invalid range {start}-{end}")));
        }
        let range_end_excl = end
            .checked_add(1)
            .ok_or_else(|| StoreError::Http("range end overflow".into()))?;
        let mut prev_end = start;
        for (i, row) in rows.iter().enumerate() {
            let len = row.dst.len() as u64;
            let row_end = row
                .abs_off
                .checked_add(len)
                .ok_or_else(|| StoreError::Http("row offset overflow".into()))?;
            if row.abs_off < start || row_end > range_end_excl {
                return Err(StoreError::Http(format!(
                    "row {i} [{}, {}) outside range [{start}, {range_end_excl})",
                    row.abs_off, row_end
                )));
            }
            if row.abs_off < prev_end {
                return Err(StoreError::Http(format!(
                    "range rows overlap or are unsorted at row {i}"
                )));
            }
            prev_end = row_end;
        }
        let raw_path = format!("/{bucket}/{key}");
        let encoded = sigv4::canonical_uri(&raw_path);
        let attempts = self.endpoints.len();
        if attempts == 0 {
            return Err(StoreError::Http("no endpoint".into()));
        }
        let total = match self.request_timeout {
            Some(t) => t.min(timeout),
            None => timeout,
        };
        let total = if total.is_zero() {
            Duration::from_millis(1)
        } else {
            total
        };
        let mut last_err: Option<StoreError> = None;
        for _ in 0..attempts {
            let endpoint = self.endpoint().to_string();
            let authority = endpoint.strip_prefix("http://").unwrap_or(&endpoint);
            let mut extra = BTreeMap::new();
            extra.insert("range".to_string(), format!("bytes={start}-{end}"));
            let headers = self.signed_headers("GET", &raw_path, "", &endpoint, extra);
            let fut = self.client.request_range_parts(
                "GET",
                authority,
                &encoded,
                "",
                &headers,
                start,
                end,
                rows.as_mut_slice(),
            );
            let res = match tokio::time::timeout(total, fut).await {
                Ok(Ok(r)) => return Ok(r),
                Ok(Err(e)) => http_err_to_store(e),
                Err(_) => {
                    StoreError::Timeout(format!("range get timeout after {}ms", total.as_millis()))
                }
            };
            last_err = Some(res);
        }
        Err(last_err.unwrap_or_else(|| StoreError::Http("no endpoint".into())))
    }

    /// Initiate an S3 Multipart Upload: POST `/{bucket}/{key}?uploads=`
    /// with the same `x-amz-meta-*` metadata headers as a plain PUT and an
    /// empty body. Returns the parsed `<UploadId>` on HTTP 200.
    pub async fn create_multipart(
        &self,
        bucket: &str,
        key: &str,
        meta: &BTreeMap<String, String>,
    ) -> Result<super::CreateMultipartResult, StoreError> {
        let raw_path = format!("/{bucket}/{key}");
        let mut extra = BTreeMap::new();
        for (k, v) in meta {
            let name = if k.starts_with("x-amz-meta-") {
                k.to_ascii_lowercase()
            } else {
                format!("x-amz-meta-{}", k.to_ascii_lowercase())
            };
            extra.insert(name, v.clone());
        }
        // Empty body still carries Content-Length: 0 (no chunked framing).
        let resp = self
            .send_raw("POST", &raw_path, "uploads=", extra, Some(&[]), true)
            .await?;
        let upload_id = if resp.status == 200 {
            parse_upload_id(&resp.body)
        } else {
            None
        };
        Ok(super::CreateMultipartResult {
            status: resp.status,
            upload_id,
        })
    }

    /// Stage one multipart part via RustFS NIXL RDMA: empty-body
    /// `PUT /{bucket}/{key}?partNumber=N&uploadId=...` with the three NIXL
    /// headers covered by SigV4.
    ///
    /// A single endpoint attempt is made without fail-over because an
    /// uncertain native transfer must not be raced by a second endpoint.
    pub async fn upload_part_rdma(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        part_number: u32,
        rdma_headers: &RdmaHeaders,
        expected_len: usize,
    ) -> Result<super::UploadPartRdmaResult, StoreError> {
        if self.endpoints.is_empty() {
            return Err(StoreError::Http("no endpoint".into()));
        }
        let raw_path = format!("/{bucket}/{key}");
        let encoded = sigv4::canonical_uri(&raw_path);
        let query = build_query(&[
            ("partNumber", part_number.to_string()),
            ("uploadId", upload_id.to_string()),
        ]);
        let endpoint = self.endpoint().to_string();
        let authority = endpoint.strip_prefix("http://").unwrap_or(&endpoint);
        let mut extra = BTreeMap::new();
        extra.insert(
            "x-rustfs-nixl-agent".to_string(),
            rdma_headers.agent.clone(),
        );
        extra.insert(
            "x-rustfs-nixl-metadata".to_string(),
            rdma_headers.metadata.clone(),
        );
        extra.insert(
            "x-rustfs-nixl-buffer".to_string(),
            rdma_headers.buffer.clone(),
        );
        let headers = self.signed_headers("PUT", &raw_path, &query, &endpoint, extra);
        let fut = self.client.request_parts_inner(
            "PUT",
            authority,
            &encoded,
            &query,
            &headers,
            Some(&[]),
            true,
            MAX_RESPONSE_BODY,
        );
        let resp = match await_http(self.request_timeout, fut).await {
            Ok(r) => r,
            Err(e) => {
                return Ok(super::UploadPartRdmaResult::Uncertain {
                    reason: e.to_string(),
                })
            }
        };
        if resp.status != 200 {
            if resp.status >= 500 {
                return Ok(super::UploadPartRdmaResult::Uncertain {
                    reason: format!("HTTP status {}", resp.status),
                });
            }
            return Ok(super::UploadPartRdmaResult::Declined {
                status: resp.status,
            });
        }
        let reply = resp
            .headers
            .get("x-amz-rdma-reply")
            .and_then(|v| v.trim().parse::<u16>().ok());
        if reply != Some(200) {
            return Ok(super::UploadPartRdmaResult::Declined { status: 200 });
        }
        if !resp.body.is_empty() {
            return Ok(super::UploadPartRdmaResult::Declined { status: 200 });
        }
        let bytes = resp
            .headers
            .get("x-amz-rdma-bytes-transferred")
            .and_then(|v| v.trim().parse::<usize>().ok());
        let bytes_ok = if expected_len == 0 {
            matches!(bytes, None | Some(0))
        } else {
            bytes == Some(expected_len)
        };
        if !bytes_ok {
            return Ok(super::UploadPartRdmaResult::Declined { status: 200 });
        }
        let etag = resp
            .headers
            .get("etag")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        match etag {
            Some(etag) => Ok(super::UploadPartRdmaResult::RdmaPartOk { etag }),
            None => Ok(super::UploadPartRdmaResult::Declined { status: 200 }),
        }
    }

    /// Complete a multipart upload with the given (part number, ETag) pairs.
    /// POST `/{bucket}/{key}?uploadId=...` with an XML body and
    /// `Content-Type: application/xml`. Returns the HTTP status.
    pub async fn complete_multipart(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
        parts: &[(u32, String)],
    ) -> Result<u16, StoreError> {
        let query = build_query(&[("uploadId", upload_id.to_string())]);
        let mut xml = String::from("<CompleteMultipartUpload>");
        for (num, etag) in parts {
            xml.push_str("<Part><PartNumber>");
            xml.push_str(&num.to_string());
            xml.push_str("</PartNumber><ETag>");
            xml.push_str(&xml_escape(etag));
            xml.push_str("</ETag></Part>");
        }
        xml.push_str("</CompleteMultipartUpload>");
        let body = xml.into_bytes();
        let mut extra = BTreeMap::new();
        extra.insert("content-type".to_string(), "application/xml".to_string());
        let resp = self
            .call("POST", bucket, key, &query, extra, Some(&body))
            .await?;
        Ok(resp.status)
    }

    /// Best-effort abort of an in-progress multipart upload: DELETE
    /// `/{bucket}/{key}?uploadId=...`. Returns the HTTP status.
    pub async fn abort_multipart(
        &self,
        bucket: &str,
        key: &str,
        upload_id: &str,
    ) -> Result<u16, StoreError> {
        let query = build_query(&[("uploadId", upload_id.to_string())]);
        let resp = self
            .call("DELETE", bucket, key, &query, BTreeMap::new(), Some(&[]))
            .await?;
        Ok(resp.status)
    }
}

#[async_trait]
impl ObjectStore for S3Store {
    async fn get(&self, bucket: &str, key: &str) -> Result<GetObject, StoreError> {
        self.get_opts(bucket, key, &super::CallOpts::default())
            .await
    }

    async fn get_opts(
        &self,
        bucket: &str,
        key: &str,
        opts: &super::CallOpts,
    ) -> Result<GetObject, StoreError> {
        let raw_path = format!("/{bucket}/{key}");
        let parsed = self
            .send_raw_opts(
                "GET",
                &raw_path,
                "",
                BTreeMap::new(),
                None,
                true,
                opts.max_body,
                opts.timeout,
            )
            .await?;
        Ok(GetObject {
            status: parsed.status,
            headers: parsed.headers,
            body: parsed.body,
            chunked: false,
        })
    }

    async fn put(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
    ) -> Result<PutObjectResult, StoreError> {
        self.put_opts(bucket, key, body, meta, &super::CallOpts::default())
            .await
    }

    async fn put_opts(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
        opts: &super::CallOpts,
    ) -> Result<PutObjectResult, StoreError> {
        if body.len() > opts.max_body {
            return Err(StoreError::TooLarge(body.len()));
        }
        let mut extra = BTreeMap::new();
        for (k, v) in meta {
            let name = if k.starts_with("x-amz-meta-") {
                k.to_ascii_lowercase()
            } else {
                format!("x-amz-meta-{}", k.to_ascii_lowercase())
            };
            extra.insert(name, v.clone());
        }
        extra.insert("content-type".into(), "application/octet-stream".into());
        let raw_path = format!("/{bucket}/{key}");
        let parsed = self
            .send_raw_opts(
                "PUT",
                &raw_path,
                "",
                extra,
                Some(body),
                false,
                opts.max_body,
                opts.timeout,
            )
            .await?;
        Ok(PutObjectResult {
            status: parsed.status,
            etag: parsed.etag,
        })
    }

    async fn put_conditional(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
        if_match: Option<&str>,
    ) -> Result<PutObjectResult, StoreError> {
        let mut extra = BTreeMap::new();
        for (k, v) in meta {
            let name = if k.starts_with("x-amz-meta-") {
                k.to_ascii_lowercase()
            } else {
                format!("x-amz-meta-{}", k.to_ascii_lowercase())
            };
            extra.insert(name, v.clone());
        }
        extra.insert("content-type".into(), "application/octet-stream".into());
        if let Some(etag) = if_match {
            extra.insert("if-match".into(), etag.to_string());
        }
        let resp = self
            .call_fast("PUT", bucket, key, "", extra, Some(body))
            .await?;
        Ok(PutObjectResult {
            status: resp.status,
            etag: resp.etag,
        })
    }

    async fn head(&self, bucket: &str, key: &str) -> Result<GetObject, StoreError> {
        let resp = self
            .call("HEAD", bucket, key, "", BTreeMap::new(), None)
            .await?;
        Ok(GetObject {
            status: resp.status,
            headers: resp.headers,
            body: Vec::new(),
            chunked: false,
        })
    }

    async fn delete_objects(
        &self,
        bucket: &str,
        keys: &[String],
    ) -> Result<DeleteResult, StoreError> {
        let mut xml = String::from("<Delete>");
        for k in keys {
            xml.push_str("<Object><Key>");
            xml.push_str(&xml_escape(k));
            xml.push_str("</Key></Object>");
        }
        xml.push_str("</Delete>");
        let body = xml.into_bytes();
        let digest = Md5::digest(&body);
        let mut extra = BTreeMap::new();
        extra.insert("content-type".into(), "application/xml".into());
        extra.insert(
            "content-md5".into(),
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, digest),
        );
        let query = "delete=".to_string();
        let resp = self
            .call_bucket_fast("POST", bucket, &query, extra, Some(&body))
            .await?;
        let mut deleted = Vec::new();
        let mut errors = Vec::new();
        if resp.status == 200 {
            parse_delete_result(&resp.body, &mut deleted, &mut errors);
        }
        Ok(DeleteResult {
            status: resp.status,
            deleted,
            errors,
        })
    }

    async fn list(
        &self,
        bucket: &str,
        prefix: Option<&str>,
        max_keys: Option<u32>,
        continuation_token: Option<&str>,
    ) -> Result<ListResult, StoreError> {
        let mut params: Vec<(&str, String)> = vec![("list-type", "2".into())];
        if let Some(p) = prefix {
            params.push(("prefix", p.to_string()));
        }
        if let Some(m) = max_keys {
            params.push(("max-keys", m.to_string()));
        }
        if let Some(t) = continuation_token {
            params.push(("continuation-token", t.to_string()));
        }
        let query = build_query(&params);
        let resp = self
            .call_bucket_fast("GET", bucket, &query, BTreeMap::new(), None)
            .await?;
        if resp.status != 200 {
            return Ok(ListResult {
                status: resp.status,
                keys: vec![],
                next_token: None,
            });
        }
        let xml = String::from_utf8_lossy(&resp.body);
        let parsed: XmlList =
            quick_xml::de::from_str(&xml).map_err(|e| StoreError::Parse(e.to_string()))?;
        let keys = parsed
            .contents
            .into_iter()
            .map(|c| ListEntry {
                key: c.key,
                size: c.size.unwrap_or(0),
                etag: c.etag.unwrap_or_default().trim_matches('"').to_string(),
                last_modified: c.last_modified.as_deref().and_then(parse_last_modified_ms),
            })
            .collect();
        Ok(ListResult {
            status: 200,
            keys,
            next_token: parsed.next_token.filter(|s| !s.is_empty()),
        })
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Extract the text of the first `<UploadId>` element from an S3
/// InitiateMultipartUploadResult document. Returns None on malformed XML or
/// an empty/missing element.
fn parse_upload_id(body: &[u8]) -> Option<String> {
    use quick_xml::events::Event;
    use quick_xml::Reader;
    let mut reader = Reader::from_reader(body);
    let mut buf = Vec::new();
    let mut in_upload_id = false;
    let mut text = String::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let full = String::from_utf8_lossy(e.name().as_ref()).to_string();
                let name = full.rsplit(':').next().unwrap_or(&full);
                in_upload_id = name == "UploadId";
            }
            Ok(Event::Text(e)) if in_upload_id => {
                let t = e
                    .unescape()
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| String::from_utf8_lossy(e.as_ref()).to_string());
                text.push_str(&t);
            }
            Ok(Event::End(e)) => {
                let full = String::from_utf8_lossy(e.name().as_ref()).to_string();
                let name = full.rsplit(':').next().unwrap_or(&full);
                if name == "UploadId" {
                    let trimmed = text.trim();
                    return if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    };
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::s3::UploadPartRdmaResult;
    use std::sync::atomic::AtomicUsize;
    use tokio::net::TcpListener;

    #[test]
    fn url_parsing() {
        assert_eq!(
            parse_url("http://127.0.0.1:9100/b/k?x=1").unwrap(),
            ("127.0.0.1:9100".into(), "/b/k".into(), "x=1".into())
        );
        assert_eq!(
            parse_url("http://host").unwrap(),
            ("host".into(), "/".into(), "".into())
        );
        assert!(matches!(
            parse_url("https://h/"),
            Err(HttpError::HttpsUnsupported)
        ));
        assert!(matches!(
            parse_url("ftp://h/"),
            Err(HttpError::InvalidUrl(_))
        ));
        assert!(matches!(
            parse_url("http:///x"),
            Err(HttpError::InvalidUrl(_))
        ));
    }

    #[test]
    fn error_conversion() {
        assert_eq!(http_err_to_store(HttpError::Chunked), StoreError::Chunked);
        assert_eq!(
            http_err_to_store(HttpError::MissingContentLength),
            StoreError::MissingContentLength
        );
        assert_eq!(
            http_err_to_store(HttpError::ShortBody {
                expected: 2,
                got: 1
            }),
            StoreError::ShortBody {
                expected: 2,
                got: 1
            }
        );
        assert!(matches!(
            http_err_to_store(HttpError::Parse("x".into())),
            StoreError::Parse(_)
        ));
        assert!(matches!(
            http_err_to_store(HttpError::InvalidUrl("x".into())),
            StoreError::Http(_)
        ));
        assert_eq!(xml_escape("a<b>&c"), "a&lt;b&gt;&amp;c");
    }

    async fn spawn_server(responses: Vec<Vec<u8>>) -> (String, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let c2 = count.clone();
        tokio::spawn(async move {
            // One connection, serve all responses sequentially until exhausted.
            if let Ok((mut stream, _)) = listener.accept().await {
                for resp in responses {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    c2.fetch_add(1, Ordering::SeqCst);
                    stream.write_all(&resp).await.unwrap();
                }
            }
        });
        (format!("http://{addr}"), count)
    }

    #[tokio::test]
    async fn get_keepalive_and_head() {
        let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nX-Test: Ab\r\n\r\nhello".to_vec();
        let resp_head = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n".to_vec();
        let (url, count) = spawn_server(vec![resp, resp_head]).await;
        let client = HttpClient::default();
        let mut headers = BTreeMap::new();
        headers.insert("x-a".into(), "b".into());
        let r = client
            .request("GET", &format!("{url}/x?q=1"), &headers, None)
            .await
            .unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.body, b"hello");
        assert_eq!(r.headers.get("x-test").unwrap(), "Ab");
        let r2 = client
            .request("HEAD", &format!("{url}/x"), &BTreeMap::new(), None)
            .await
            .unwrap();
        assert_eq!(r2.status, 200);
        assert!(r2.body.is_empty());
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn stale_pooled_connection_retries_fresh() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let c2 = count.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let n = c2.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = stream.read(&mut buf).await;
                    let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";
                    let _ = stream.write_all(resp).await;
                    if n == 0 {
                        // Close right after the response without a Connection header.
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    } else {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                });
            }
        });
        let client = HttpClient::default();
        let r1 = client
            .request("GET", &format!("http://{addr}/x"), &BTreeMap::new(), None)
            .await
            .unwrap();
        assert_eq!(r1.body, b"hello");
        // Wait for the server side of the pooled connection to close it.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let r2 = client
            .request("GET", &format!("http://{addr}/y"), &BTreeMap::new(), None)
            .await
            .unwrap();
        assert_eq!(r2.body, b"hello");
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn chunked_and_missing_length_errors() {
        let chunked =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n"
                .to_vec();
        let (url, _) = spawn_server(vec![chunked]).await;
        let client = HttpClient::default();
        assert_eq!(
            client
                .request("GET", &format!("{url}/x"), &BTreeMap::new(), None)
                .await
                .unwrap_err(),
            HttpError::Chunked
        );

        let no_len = b"HTTP/1.1 200 OK\r\n\r\nhello".to_vec();
        let (url, _) = spawn_server(vec![no_len]).await;
        let client = HttpClient::default();
        assert_eq!(
            client
                .request("GET", &format!("{url}/x"), &BTreeMap::new(), None)
                .await
                .unwrap_err(),
            HttpError::MissingContentLength
        );
    }

    #[tokio::test]
    async fn short_body_and_dead_server() {
        let short = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nhell".to_vec();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let _ = stream.write_all(&short).await;
            }
        });
        let client = HttpClient::default();
        let err = client
            .request("GET", &format!("http://{addr}/x"), &BTreeMap::new(), None)
            .await
            .unwrap_err();
        assert_eq!(
            err,
            HttpError::ShortBody {
                expected: 10,
                got: 4
            }
        );
        // Connection refused on unused port.
        let l2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = l2.local_addr().unwrap();
        drop(l2);
        let err = client
            .request("GET", &format!("http://{addr2}/x"), &BTreeMap::new(), None)
            .await
            .unwrap_err();
        assert!(matches!(err, HttpError::Connect(_)));
    }

    #[tokio::test]
    async fn post_with_body_and_no_content_length_response() {
        let resp = b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n".to_vec();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::<u8>::new()));
        let seen2 = seen.clone();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                seen2.lock().await.extend_from_slice(&buf[..n]);
                // read remaining body based on content-length
                let text = String::from_utf8_lossy(&buf[..n]).to_string();
                if let Some(cl) = text
                    .lines()
                    .find_map(|l| l.strip_prefix("Content-Length: "))
                {
                    let cl: usize = cl.trim().parse().unwrap_or(0);
                    let body_start = text.find("\r\n\r\n").map(|i| i + 4).unwrap_or(n);
                    let have = n - body_start;
                    if have < cl {
                        let mut rest = vec![0u8; cl - have];
                        let _ = stream.read_exact(&mut rest).await;
                        seen2.lock().await.extend_from_slice(&rest);
                    }
                }
                stream.write_all(&resp).await.unwrap();
            }
        });
        let client = HttpClient::default();
        let r = client
            .request(
                "POST",
                &format!("http://{addr}/x"),
                &BTreeMap::new(),
                Some(b"abc"),
            )
            .await
            .unwrap();
        assert_eq!(r.status, 204);
        let seen_text = String::from_utf8_lossy(&seen.lock().await).to_string();
        assert!(seen_text.contains("Content-Length: 3"));
        assert!(seen_text.ends_with("abc"));
    }

    #[tokio::test]
    async fn s3_store_error_paths_and_xml_parse() {
        // Response list + 404 + delete XML in sequence on one server connection; use separate clients/servers.
        let list_body = b"<ListBucketResult><Contents><Key>kv/a</Key><Size>3</Size><ETag>\"e\"</ETag></Contents><NextContinuationToken>t</NextContinuationToken></ListBucketResult>";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
            list_body.len(),
            String::from_utf8_lossy(list_body)
        )
        .into_bytes();
        let (url, _) = spawn_server(vec![resp]).await;
        let store = S3Store::new(
            vec![url.trim_end_matches('/').to_string(), url.clone()],
            "b",
            "us-east-1",
            Credentials {
                access_key_id: "AK".into(),
                secret_access_key: "SK".into(),
                session_token: None,
            },
        );
        let r = store
            .list("b", Some("kv/"), Some(10), Some("tok"))
            .await
            .unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.keys[0].key, "kv/a");
        assert_eq!(r.keys[0].size, 3);
        assert_eq!(r.keys[0].etag, "e");
        assert_eq!(r.next_token.as_deref(), Some("t"));

        // Non-200 list returns status only.
        let resp = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec();
        let (url, _) = spawn_server(vec![resp]).await;
        let store = S3Store::new(
            vec![url],
            "b",
            "us-east-1",
            Credentials {
                access_key_id: "AK".into(),
                secret_access_key: "SK".into(),
                session_token: None,
            },
        );
        let r = store.list("b", None, None, None).await.unwrap();
        assert_eq!(r.status, 404);

        // Bad XML gives parse error.
        let body = b"<not-xml";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            String::from_utf8_lossy(body)
        )
        .into_bytes();
        let (url, _) = spawn_server(vec![resp]).await;
        let store = S3Store::new(
            vec![url],
            "b",
            "us-east-1",
            Credentials {
                access_key_id: "AK".into(),
                secret_access_key: "SK".into(),
                session_token: None,
            },
        );
        assert!(matches!(
            store.list("b", None, None, None).await,
            Err(StoreError::Parse(_))
        ));

        // DeleteObjects 200 with deleted key.
        let body = b"<DeleteResult><Deleted><Key>kv/a</Key></Deleted></DeleteResult>";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            String::from_utf8_lossy(body)
        )
        .into_bytes();
        let (url, _) = spawn_server(vec![resp]).await;
        let store = S3Store::new(
            vec![url],
            "b",
            "us-east-1",
            Credentials {
                access_key_id: "AK".into(),
                secret_access_key: "SK".into(),
                session_token: None,
            },
        );
        let d = store.delete_objects("b", &["kv/a".into()]).await.unwrap();
        assert_eq!(d.deleted, vec!["kv/a".to_string()]);

        // Put returns etag.
        let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nETag: \"abc\"\r\n\r\n".to_vec();
        let (url, _) = spawn_server(vec![resp]).await;
        let store = S3Store::new(
            vec![url],
            "b",
            "us-east-1",
            Credentials {
                access_key_id: "AK".into(),
                secret_access_key: "SK".into(),
                session_token: None,
            },
        );
        let mut meta = BTreeMap::new();
        meta.insert("kv-ns".into(), "n".into());
        meta.insert("x-amz-meta-other".into(), "o".into());
        let p = store.put("b", "kv/a", b"data", &meta).await.unwrap();
        assert_eq!(p.status, 200);
        assert_eq!(p.etag.as_deref(), Some("\"abc\""));

        // Get + head.
        let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nabcd".to_vec();
        let (url, count) = spawn_server(vec![resp]).await;
        let store = S3Store::new(
            vec![url],
            "b",
            "us-east-1",
            Credentials {
                access_key_id: "AK".into(),
                secret_access_key: "SK".into(),
                session_token: None,
            },
        );
        let g = store.get("b", "kv/a").await.unwrap();
        assert_eq!(g.body, b"abcd");
        assert_eq!(count.load(Ordering::SeqCst), 1);
        let store = S3Store::new(
            vec!["http://127.0.0.1:1".into()],
            "b",
            "us-east-1",
            Credentials {
                access_key_id: "AK".into(),
                secret_access_key: "SK".into(),
                session_token: None,
            },
        );
        assert!(matches!(
            store.get("b", "kv/a").await,
            Err(StoreError::Http(_))
        ));
    }
    #[test]
    fn delete_result_element_order_parsing() {
        // RustFS legacy order: Error has Code before Key; Deleted has
        // DeleteMarker/DeleteMarkerVersionId before Key.
        let rustfs = br#"<DeleteResult><Error><Code>AccessDenied</Code><Key>kv/b</Key></Error><Deleted><DeleteMarker>true</DeleteMarker><DeleteMarkerVersionId>1</DeleteMarkerVersionId><Key>kv/a</Key></Deleted></DeleteResult>"#;
        let mut deleted = Vec::new();
        let mut errors = Vec::new();
        parse_delete_result(rustfs, &mut deleted, &mut errors);
        assert_eq!(deleted, vec!["kv/a".to_string()]);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].key, "kv/b");
        assert_eq!(errors[0].code, "AccessDenied");
        // AWS order: Key before Code.
        let aws = br#"<DeleteResult><Deleted><Key>k1</Key></Deleted><Error><Key>k2</Key><Code>NoSuchKey</Code></Error></DeleteResult>"#;
        deleted.clear();
        errors.clear();
        parse_delete_result(aws, &mut deleted, &mut errors);
        assert_eq!(deleted, vec!["k1".to_string()]);
        assert_eq!(errors[0].key, "k2");
        assert_eq!(errors[0].code, "NoSuchKey");
        // Namespaced XML tags.
        let ns_xml = br#"<s3:DeleteResult xmlns:s3="http://s3.amazonaws.com/doc/2006-03-01/"><s3:Deleted><s3:Key>a&lt;b</s3:Key></s3:Deleted></s3:DeleteResult>"#;
        deleted.clear();
        errors.clear();
        parse_delete_result(ns_xml, &mut deleted, &mut errors);
        assert_eq!(deleted, vec!["a<b".to_string()]);
        assert!(errors.is_empty());
    }

    #[test]
    fn retry_conditions_and_config() {
        assert!(retryable_stale_error(&HttpError::Io("reset".into())));
        assert!(retryable_stale_error(&HttpError::ShortBody {
            expected: 0,
            got: 0
        }));
        assert!(!retryable_stale_error(&HttpError::LengthMismatch {
            expected: 4,
            got: 5
        }));
        assert!(!retryable_stale_error(&HttpError::VerifyHeader(
            "xxh3".into()
        )));
        assert!(!retryable_stale_error(&HttpError::Chunked));
        assert!(!retryable_stale_error(&HttpError::Timeout("x".into())));
        let cfg = HttpConfig::default();
        assert_eq!(cfg.max_idle_per_host, 8);
        assert!(cfg.keepalive);
        assert!(cfg.read_timeout > Duration::from_secs(0));
        let client = HttpClient::new(3);
        assert_eq!(client.config().max_idle_per_host, 3);
    }

    #[tokio::test]
    async fn read_timeout_returns_timeout_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                // Hold the connection open without sending a response.
                tokio::time::sleep(Duration::from_secs(2)).await;
                drop(stream);
            }
        });
        let cfg = HttpConfig {
            read_timeout: Duration::from_millis(50),
            ..HttpConfig::default()
        };
        let client = HttpClient::with_config(cfg);
        let err = client
            .request("GET", &format!("http://{addr}/x"), &BTreeMap::new(), None)
            .await
            .unwrap_err();
        assert!(matches!(err, HttpError::Timeout(_)), "{err:?}");
        // S3Store also maps the read timeout into StoreError::Timeout.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((stream, _)) = listener.accept().await {
                tokio::time::sleep(Duration::from_secs(2)).await;
                drop(stream);
            }
        });
        let cfg = HttpConfig {
            read_timeout: Duration::from_millis(50),
            total_timeout: Some(Duration::from_millis(80)),
            ..HttpConfig::default()
        };
        let store = S3Store::with_http_config(
            vec![format!("http://{addr}")],
            "b",
            "us-east-1",
            Credentials {
                access_key_id: "AK".into(),
                secret_access_key: "SK".into(),
                session_token: None,
            },
            cfg,
        );
        let err = store.list("b", None, None, None).await.unwrap_err();
        assert!(matches!(err, StoreError::Timeout(_)), "{err:?}");
        assert_eq!(store.http_config().max_idle_per_host, 8);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn tcp_keepalive_socket_options() {
        use std::os::unix::io::AsRawFd;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = listener.accept().await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        });
        let stream = TcpStream::connect(addr).await.unwrap();
        let mut cfg = HttpConfig {
            keepalive_idle: Duration::from_secs(42),
            keepalive_interval: Duration::from_secs(7),
            keepalive_count: 5,
            ..HttpConfig::default()
        };
        apply_tcp_keepalive(&stream, &cfg);
        let fd = stream.as_raw_fd();
        let get = |level: libc::c_int, opt: libc::c_int| -> libc::c_int {
            let mut v: libc::c_int = 0;
            let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
            unsafe {
                libc::getsockopt(
                    fd,
                    level,
                    opt,
                    &mut v as *mut _ as *mut libc::c_void,
                    &mut len,
                );
            }
            v
        };
        assert_eq!(get(libc::SOL_SOCKET, libc::SO_KEEPALIVE), 1);
        assert_eq!(get(libc::IPPROTO_TCP, libc::TCP_KEEPIDLE), 42);
        assert_eq!(get(libc::IPPROTO_TCP, libc::TCP_KEEPINTVL), 7);
        assert_eq!(get(libc::IPPROTO_TCP, libc::TCP_KEEPCNT), 5);
        cfg.keepalive = false;
        apply_tcp_keepalive(&stream, &cfg);
        assert_eq!(get(libc::SOL_SOCKET, libc::SO_KEEPALIVE), 0);
    }

    #[tokio::test]
    async fn request_into_stale_pool_retries_fresh_and_headers_verified() {
        let h = b"abc".to_vec();
        let xxh = format!("{:016x}", xxhash_rust::xxh3::xxh3_64(&h));
        let xxh_for_resp = xxh.clone();
        let make_resp = move || {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nx-amz-meta-kv-ns: ns\r\nx-amz-meta-kv-key: k\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {xxh_for_resp}\r\n\r\nabc"
            )
            .into_bytes()
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let c2 = count.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let n = c2.fetch_add(1, Ordering::SeqCst);
                let resp = make_resp();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf).await;
                    let _ = stream.write_all(&resp).await;
                    if n == 0 {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    } else {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                });
            }
        });
        let client = HttpClient::default();
        let spec = GetSpec {
            expected_len: 3,
            ns_id: "ns",
            key_id: "k",
            parent: "-",
            mac_key: None,
        };
        let mut dst = [0u8; 3];
        let r = client
            .request_into(
                "GET",
                &format!("http://{addr}/a"),
                &BTreeMap::new(),
                None,
                &spec,
                &mut dst,
            )
            .await
            .unwrap();
        assert_eq!(r.xxh3, xxh);
        assert_eq!(&dst, b"abc");
        tokio::time::sleep(Duration::from_millis(80)).await;
        let mut dst2 = [0u8; 3];
        let r2 = client
            .request_into(
                "GET",
                &format!("http://{addr}/b"),
                &BTreeMap::new(),
                None,
                &spec,
                &mut dst2,
            )
            .await
            .unwrap();
        assert_eq!(r2.status, 200);
        assert_eq!(count.load(Ordering::SeqCst), 2);
        // A real length mismatch must not be retried on a fresh connection.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mismatches = Arc::new(AtomicUsize::new(0));
        let m2 = mismatches.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                m2.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello")
                    .await;
            }
        });
        let mut dst3 = [0u8; 3];
        let err = client
            .request_into(
                "GET",
                &format!("http://{addr}/c"),
                &BTreeMap::new(),
                None,
                &spec,
                &mut dst3,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, HttpError::LengthMismatch { .. }));
        assert_eq!(mismatches.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn response_body_limit_chunked_read_and_parts_request() {
        // Oversized Content-Length is rejected before allocation.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let too_big = MAX_RESPONSE_BODY + 1;
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Length: {too_big}\r\n\r\n");
                let _ = stream.write_all(resp.as_bytes()).await;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        let client = HttpClient::default();
        let err = client
            .request("GET", &format!("http://{addr}/big"), &BTreeMap::new(), None)
            .await
            .unwrap_err();
        assert_eq!(err, HttpError::TooLarge(too_big));
        assert!(matches!(http_err_to_store(err), StoreError::TooLarge(_)));

        // Large body read directly into the final Vec slice (no 64 KiB temp).
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let body_len = 200 * 1024;
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {body_len}\r\n\r\n");
                let _ = stream.write_all(head.as_bytes()).await;
                // Write in several chunks to force multiple reads.
                for chunk in 0..4 {
                    let data = vec![chunk as u8; body_len / 4];
                    let _ = stream.write_all(&data).await;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        let resp = client
            .request(
                "GET",
                &format!("http://{addr}/large"),
                &BTreeMap::new(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body.len(), body_len);
        assert_eq!(resp.body[0], 0);
        assert_eq!(resp.body[body_len - 1], 3);

        // Zero-parse request_into_parts with lowercase headers.
        let h = b"xyz".to_vec();
        let xxh = format!("{:016x}", xxhash_rust::xxh3::xxh3_64(&h));
        let xxh_srv = xxh.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let authority = format!("{addr}");
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                assert!(req.starts_with("GET /bucket/key?x=1 HTTP/1.1\r\n"), "{req}");
                assert!(req.contains("Host: 127.0.0.1:"), "{req}");
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nx-amz-meta-kv-ns: ns\r\nx-amz-meta-kv-key: k\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {xxh_srv}\r\n\r\nxyz"
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        });
        let spec = GetSpec {
            expected_len: 3,
            ns_id: "ns",
            key_id: "k",
            parent: "-",
            mac_key: None,
        };
        let mut dst = [0u8; 3];
        let r = client
            .request_into_parts(
                "GET",
                &authority,
                "/bucket/key",
                "x=1",
                &BTreeMap::new(),
                None,
                &spec,
                &mut dst,
            )
            .await
            .unwrap();
        assert_eq!(&dst, b"xyz");
        assert_eq!(r.xxh3, xxh);
    }

    #[tokio::test]
    async fn response_header_view_mac_positive_negative_and_trim() {
        use crate::xxh3::{kv_mac_hex_with_key, kv_mac_key_from_secret};
        let body = b"abc".to_vec();
        let xxh = format!("{:016x}", xxhash_rust::xxh3::xxh3_64(&body));
        let derived = kv_mac_key_from_secret(b"secret");
        let mac = kv_mac_hex_with_key(&derived, "ns", "k", &xxh);
        let spec = GetSpec {
            expected_len: 3,
            ns_id: "ns",
            key_id: "k",
            parent: "-",
            mac_key: Some(derived),
        };
        let mut resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nX-Amz-Meta-Kv-Ns: wrong\r\nx-amz-meta-kv-ns:   ns  \r\nx-amz-meta-kv-key: k\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {xxh}\r\nx-amz-meta-kv-mac: {mac}\r\nConnection: keep-alive\r\n\r\nabc"
        );
        let (url, _) = spawn_server(vec![resp.clone().into_bytes()]).await;
        let client = HttpClient::default();
        let mut dst = [0u8; 3];
        let r = client
            .request_into(
                "GET",
                &format!("{url}/x"),
                &BTreeMap::new(),
                None,
                &spec,
                &mut dst,
            )
            .await
            .unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.bytes_read, 3);
        assert_eq!(r.xxh3, xxh);
        assert_eq!(&dst, b"abc");
        // Fast 200 path does not build a response header map.
        assert!(r.headers.is_empty());

        // Wrong MAC is rejected even when the xxh3 header is valid.
        resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nx-amz-meta-kv-ns: ns\r\nx-amz-meta-kv-key: k\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {xxh}\r\nx-amz-meta-kv-mac: {}\r\n\r\nabc",
            "0".repeat(64)
        );
        let (url, _) = spawn_server(vec![resp.into_bytes()]).await;
        let mut dst2 = [0u8; 3];
        let err = client
            .request_into(
                "GET",
                &format!("{url}/x"),
                &BTreeMap::new(),
                None,
                &spec,
                &mut dst2,
            )
            .await
            .unwrap_err();
        assert_eq!(err, HttpError::VerifyHeader("mac".into()));

        // Missing MAC with a configured key is rejected.
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nx-amz-meta-kv-ns: ns\r\nx-amz-meta-kv-key: k\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {xxh}\r\n\r\nabc"
        );
        let (url, _) = spawn_server(vec![resp.into_bytes()]).await;
        let err = client
            .request_into(
                "GET",
                &format!("{url}/x"),
                &BTreeMap::new(),
                None,
                &spec,
                &mut [0u8; 3],
            )
            .await
            .unwrap_err();
        assert_eq!(err, HttpError::VerifyHeader("mac".into()));

        // Empty provided MAC is rejected when MAC checking is disabled.
        let no_mac_spec = GetSpec {
            expected_len: 3,
            ns_id: "ns",
            key_id: "k",
            parent: "-",
            mac_key: None,
        };
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nx-amz-meta-kv-ns: ns\r\nx-amz-meta-kv-key: k\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {xxh}\r\nx-amz-meta-kv-mac:   \r\n\r\nabc"
        );
        let (url, _) = spawn_server(vec![resp.into_bytes()]).await;
        let err = client
            .request_into(
                "GET",
                &format!("{url}/x"),
                &BTreeMap::new(),
                None,
                &no_mac_spec,
                &mut [0u8; 3],
            )
            .await
            .unwrap_err();
        assert_eq!(err, HttpError::VerifyHeader("mac".into()));

        // Non-200 keeps the bounded error body and header map behavior.
        let resp = b"HTTP/1.1 404 Not Found\r\nContent-Length: 5\r\nX-Err: y\r\n\r\nnope!".to_vec();
        let (url, _) = spawn_server(vec![resp]).await;
        let r = client
            .request_into(
                "GET",
                &format!("{url}/x"),
                &BTreeMap::new(),
                None,
                &no_mac_spec,
                &mut [0u8; 3],
            )
            .await
            .unwrap();
        assert_eq!(r.status, 404);
        assert_eq!(r.error_body, b"nope!");
        assert_eq!(r.headers.get("x-err").map(|s| s.as_str()), Some("y"));
    }

    #[tokio::test]
    async fn request_into_connection_close_is_not_pooled() {
        let body = b"abc".to_vec();
        let xxh = format!("{:016x}", xxhash_rust::xxh3::xxh3_64(&body));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let conns = Arc::new(AtomicUsize::new(0));
        let c2 = conns.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                c2.fetch_add(1, Ordering::SeqCst);
                let xxh = xxh.clone();
                tokio::spawn(async move {
                    loop {
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\nx-amz-meta-kv-ns: ns\r\nx-amz-meta-kv-key: k\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {xxh}\r\n\r\nabc"
                        );
                        if stream.write_all(resp.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        let client = HttpClient::default();
        let spec = GetSpec {
            expected_len: 3,
            ns_id: "ns",
            key_id: "k",
            parent: "-",
            mac_key: None,
        };
        let mut dst = [0u8; 3];
        for _ in 0..2 {
            let r = client
                .request_into(
                    "GET",
                    &format!("http://{addr}/x"),
                    &BTreeMap::new(),
                    None,
                    &spec,
                    &mut dst,
                )
                .await
                .unwrap();
            assert_eq!(r.status, 200);
            assert_eq!(&dst, b"abc");
        }
        assert_eq!(conns.load(Ordering::SeqCst), 2);
    }
    #[test]
    fn signing_key_cache_reuses_current_date_and_rebuilds_on_rollover() {
        let store = S3Store::new(
            vec!["http://127.0.0.1:1".into()],
            "b",
            "us-east-1",
            Credentials {
                access_key_id: "ak".into(),
                secret_access_key: "sk".into(),
                session_token: None,
            },
        );
        let k1 = store.cached_sign_key("20261223", "s3");
        let expected = sigv4::signing_key_array("sk", "20261223", "us-east-1", "s3");
        assert_eq!(k1, expected);
        // Same date returns the cached key; a different date derives a new one.
        let k2 = store.cached_sign_key("20261223", "s3");
        assert_eq!(k1, k2);
        let k3 = store.cached_sign_key("20261224", "s3");
        assert_ne!(k1, k3);
        assert_eq!(
            k3,
            sigv4::signing_key_array("sk", "20261224", "us-east-1", "s3")
        );
        let guard = store.sign_key_cache.lock().unwrap();
        assert_eq!(guard.as_ref().map(|(d, _)| d.as_str()), Some("20261224"));
    }

    async fn spawn_capture_server(responses: Vec<Vec<u8>>) -> (String, Arc<Mutex<Vec<Vec<u8>>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        tokio::spawn(async move {
            let mut idx = 0usize;
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                loop {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let mut need: Option<usize> = None;
                    loop {
                        let n = match stream.read(&mut tmp).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => n,
                        };
                        buf.extend_from_slice(&tmp[..n]);
                        if need.is_none() {
                            if let Some(pos) = find_header_end(&buf) {
                                let head = String::from_utf8_lossy(&buf[..pos]);
                                let cl = head
                                    .lines()
                                    .find_map(|l| {
                                        let lower = l.to_ascii_lowercase();
                                        lower
                                            .split_once(':')
                                            .filter(|(k, _)| k.trim() == "content-length")
                                            .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                                    })
                                    .unwrap_or(0);
                                need = Some(pos + 4 + cl);
                            }
                        }
                        if let Some(total) = need {
                            if buf.len() >= total {
                                break;
                            }
                        }
                    }
                    if buf.is_empty() || need.is_none() {
                        break;
                    }
                    seen2.lock().await.push(buf);
                    if idx >= responses.len() {
                        break;
                    }
                    let resp = responses[idx].clone();
                    idx += 1;
                    if stream.write_all(&resp).await.is_err() {
                        break;
                    }
                    let text = String::from_utf8_lossy(&resp).to_ascii_lowercase();
                    if text.contains("connection: close") {
                        break;
                    }
                }
            }
        });
        (format!("http://{addr}"), seen)
    }

    fn split_request(raw: &[u8]) -> (String, String, String, BTreeMap<String, String>, Vec<u8>) {
        let head_end = find_header_end(raw).map(|p| p + 4).unwrap_or(raw.len());
        let text = String::from_utf8_lossy(&raw[..head_end]);
        let mut lines = text.lines();
        let first = lines.next().unwrap_or("");
        let mut parts = first.split(' ');
        let method = parts.next().unwrap_or("").to_string();
        let target = parts.next().unwrap_or("");
        let (path, query) = match target.split_once('?') {
            Some((p, q)) => (p.to_string(), q.to_string()),
            None => (target.to_string(), String::new()),
        };
        let mut headers = BTreeMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }
        let body = raw[head_end.min(raw.len())..].to_vec();
        (method, path, query, headers, body)
    }

    fn creds() -> Credentials {
        Credentials {
            access_key_id: "AK".into(),
            secret_access_key: "SK".into(),
            session_token: None,
        }
    }

    fn multipart_store(url: String) -> S3Store {
        S3Store::new(vec![url], "b", "us-east-1", creds())
    }

    #[tokio::test]
    async fn multipart_create_signs_query_meta_and_parses_upload_id() {
        let xml = b"<InitiateMultipartUploadResult><UploadId> up-1 </UploadId></InitiateMultipartUploadResult>";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
            xml.len(),
            String::from_utf8_lossy(xml)
        )
        .into_bytes();
        let (url, seen) = spawn_capture_server(vec![resp]).await;
        let store = multipart_store(url);
        let mut meta = BTreeMap::new();
        meta.insert("kv-ns".to_string(), "ns".to_string());
        meta.insert("x-amz-meta-kv-key".to_string(), "k".to_string());
        let r = store.create_multipart("b", "kv/a", &meta).await.unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.upload_id.as_deref(), Some("up-1"));
        let raw = seen.lock().await[0].clone();
        let (method, path, query, headers, body) = split_request(&raw);
        assert_eq!(method, "POST");
        assert_eq!(path, "/b/kv/a");
        assert_eq!(query, "uploads=");
        assert!(body.is_empty());
        assert_eq!(headers.get("content-length").map(String::as_str), Some("0"));
        assert_eq!(
            headers.get("x-amz-meta-kv-ns").map(String::as_str),
            Some("ns")
        );
        assert_eq!(
            headers.get("x-amz-meta-kv-key").map(String::as_str),
            Some("k")
        );
        let parsed = sigv4::verify_request(
            &method,
            &path,
            &query,
            &headers,
            &body,
            &creds(),
            "us-east-1",
            sigv4::epoch_now(),
            300,
        )
        .expect("create signature");
        assert!(parsed
            .signed_headers
            .iter()
            .any(|h| h == "x-amz-meta-kv-ns"));

        // Non-200 -> status preserved, no upload id; malformed XML -> None.
        let resp = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec();
        let (url, _seen) = spawn_capture_server(vec![resp]).await;
        let r = multipart_store(url)
            .create_multipart("b", "kv/a", &BTreeMap::new())
            .await
            .unwrap();
        assert_eq!(r.status, 404);
        assert!(r.upload_id.is_none());
        let body = b"<not-xml";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            String::from_utf8_lossy(body)
        )
        .into_bytes();
        let (url, _seen) = spawn_capture_server(vec![resp]).await;
        let r = multipart_store(url)
            .create_multipart("b", "kv/a", &BTreeMap::new())
            .await
            .unwrap();
        assert_eq!(r.status, 200);
        assert!(r.upload_id.is_none());
        assert_eq!(parse_upload_id(b"<a><UploadId></UploadId></a>"), None);
        assert_eq!(
            parse_upload_id(b"<a><UploadId>u&amp;1</UploadId></a>").as_deref(),
            Some("u&1")
        );
    }

    fn rdma_part_resp(extra: &str, body: &str) -> Vec<u8> {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n{extra}\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    #[tokio::test]
    async fn upload_part_rdma_success_signs_query_and_rdma_headers() {
        let resp = rdma_part_resp(
            "ETag: \"etag-1\"\r\nx-amz-rdma-reply: 200\r\nx-amz-rdma-bytes-transferred: 64",
            "",
        );
        let (url, seen) = spawn_capture_server(vec![resp]).await;
        let store = multipart_store(url);
        let rdma = RdmaHeaders {
            agent: "sim".into(),
            metadata: "bWQ=".into(),
            buffer: "dram:0:0x1000:64".into(),
        };
        let r = store
            .upload_part_rdma("b", "kv/a", "up/1", 1, &rdma, 64)
            .await
            .unwrap();
        assert_eq!(
            r,
            UploadPartRdmaResult::RdmaPartOk {
                etag: "\"etag-1\"".into()
            }
        );
        let raw = seen.lock().await[0].clone();
        let (method, path, query, headers, body) = split_request(&raw);
        assert_eq!(method, "PUT");
        assert_eq!(path, "/b/kv/a");
        // Canonical query order and URI encoding of uploadId.
        assert_eq!(query, "partNumber=1&uploadId=up%2F1");
        assert!(body.is_empty());
        assert_eq!(headers.get("content-length").map(String::as_str), Some("0"));
        assert_eq!(
            headers.get("x-rustfs-nixl-agent").map(String::as_str),
            Some("sim")
        );
        assert_eq!(
            headers.get("x-rustfs-nixl-metadata").map(String::as_str),
            Some("bWQ=")
        );
        assert_eq!(
            headers.get("x-rustfs-nixl-buffer").map(String::as_str),
            Some("dram:0:0x1000:64")
        );
        let parsed = sigv4::verify_request(
            &method,
            &path,
            &query,
            &headers,
            &body,
            &creds(),
            "us-east-1",
            sigv4::epoch_now(),
            300,
        )
        .expect("upload part signature");
        for h in [
            "x-rustfs-nixl-agent",
            "x-rustfs-nixl-metadata",
            "x-rustfs-nixl-buffer",
        ] {
            assert!(parsed.signed_headers.iter().any(|s| s == h), "{h}");
        }
    }

    #[tokio::test]
    async fn upload_part_rdma_declines_and_uncertain_classification() {
        let rdma = RdmaHeaders {
            agent: "sim".into(),
            metadata: "bWQ=".into(),
            buffer: "dram:0:0x1000:64".into(),
        };
        // Declined: missing reply header, reply 501, bytes mismatch, missing
        // ETag, non-empty body, HTTP 4xx.
        let declined: Vec<(Vec<u8>, u16)> = vec![
            (
                rdma_part_resp("ETag: \"e\"\r\nx-amz-rdma-bytes-transferred: 64", ""),
                200,
            ),
            (
                rdma_part_resp(
                    "ETag: \"e\"\r\nx-amz-rdma-reply: 501\r\nx-amz-rdma-bytes-transferred: 64",
                    "",
                ),
                200,
            ),
            (
                rdma_part_resp(
                    "ETag: \"e\"\r\nx-amz-rdma-reply: 200\r\nx-amz-rdma-bytes-transferred: 63",
                    "",
                ),
                200,
            ),
            (
                rdma_part_resp(
                    "x-amz-rdma-reply: 200\r\nx-amz-rdma-bytes-transferred: 64",
                    "",
                ),
                200,
            ),
            (
                rdma_part_resp(
                    "ETag: \"e\"\r\nx-amz-rdma-reply: 200\r\nx-amz-rdma-bytes-transferred: 64",
                    "x",
                ),
                200,
            ),
            (
                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n".to_vec(),
                400,
            ),
        ];
        for (resp, status) in declined {
            let (url, _seen) = spawn_capture_server(vec![resp]).await;
            let r = multipart_store(url)
                .upload_part_rdma("b", "kv/a", "u", 1, &rdma, 64)
                .await
                .unwrap();
            assert_eq!(r, UploadPartRdmaResult::Declined { status });
        }
        // Zero expected length accepts an omitted or zero bytes header.
        let resp = rdma_part_resp("ETag: \"e\"\r\nx-amz-rdma-reply: 200", "");
        let (url, _seen) = spawn_capture_server(vec![resp]).await;
        let r = multipart_store(url)
            .upload_part_rdma("b", "kv/a", "u", 1, &rdma, 0)
            .await
            .unwrap();
        assert_eq!(
            r,
            UploadPartRdmaResult::RdmaPartOk {
                etag: "\"e\"".into()
            }
        );
        // Uncertain: HTTP 5xx.
        let resp = b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n".to_vec();
        let (url, _seen) = spawn_capture_server(vec![resp]).await;
        let r = multipart_store(url)
            .upload_part_rdma("b", "kv/a", "u", 1, &rdma, 64)
            .await
            .unwrap();
        assert!(matches!(r, UploadPartRdmaResult::Uncertain { .. }));
        // Uncertain: missing Content-Length / incomplete response.
        let resp = b"HTTP/1.1 200 OK\r\n\r\n".to_vec();
        let (url, _seen) = spawn_capture_server(vec![resp]).await;
        let r = multipart_store(url)
            .upload_part_rdma("b", "kv/a", "u", 1, &rdma, 64)
            .await
            .unwrap();
        assert!(matches!(r, UploadPartRdmaResult::Uncertain { .. }));
        // Uncertain: connection refused.
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        drop(l);
        let r = multipart_store(format!("http://{addr}"))
            .upload_part_rdma("b", "kv/a", "u", 1, &rdma, 64)
            .await
            .unwrap();
        assert!(matches!(r, UploadPartRdmaResult::Uncertain { .. }));
        // Uncertain: total request timeout.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut s, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        });
        let store = S3Store::with_http_config(
            vec![format!("http://{addr}")],
            "b",
            "us-east-1",
            creds(),
            HttpConfig {
                total_timeout: Some(Duration::from_millis(40)),
                ..HttpConfig::default()
            },
        );
        let r = store
            .upload_part_rdma("b", "kv/a", "u", 1, &rdma, 64)
            .await
            .unwrap();
        assert!(matches!(r, UploadPartRdmaResult::Uncertain { .. }));
        // No endpoint is a hard error.
        let empty = S3Store::new(Vec::<String>::new(), "b", "us-east-1", creds());
        assert!(matches!(
            empty.upload_part_rdma("b", "k", "u", 1, &rdma, 1).await,
            Err(StoreError::Http(_))
        ));
    }

    #[tokio::test]
    async fn multipart_complete_and_abort_preserve_xml_and_query() {
        let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_vec();
        let (url, seen) = spawn_capture_server(vec![resp]).await;
        let store = multipart_store(url);
        let parts = vec![(1u32, "\"e&<1>\"".to_string())];
        let status = store
            .complete_multipart("b", "kv/a", "up/1", &parts)
            .await
            .unwrap();
        assert_eq!(status, 200);
        let raw = seen.lock().await[0].clone();
        let (method, path, query, headers, body) = split_request(&raw);
        assert_eq!(method, "POST");
        assert_eq!(path, "/b/kv/a");
        assert_eq!(query, "uploadId=up%2F1");
        assert_eq!(
            headers.get("content-type").map(String::as_str),
            Some("application/xml")
        );
        let xml = String::from_utf8(body).unwrap();
        assert_eq!(
            xml,
            "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>\"e&amp;&lt;1&gt;\"</ETag></Part></CompleteMultipartUpload>"
        );
        let parsed = sigv4::verify_request(
            "POST",
            &path,
            &query,
            &headers,
            xml.as_bytes(),
            &creds(),
            "us-east-1",
            sigv4::epoch_now(),
            300,
        )
        .expect("complete signature");
        assert!(parsed.signed_headers.iter().any(|h| h == "content-type"));

        // Non-200 complete status is returned to the caller.
        let resp = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec();
        let (url, _seen) = spawn_capture_server(vec![resp]).await;
        assert_eq!(
            multipart_store(url)
                .complete_multipart("b", "k", "u", &parts)
                .await
                .unwrap(),
            404
        );

        // Abort sends DELETE with uploadId and returns the status.
        let resp = b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n".to_vec();
        let (url, seen) = spawn_capture_server(vec![resp]).await;
        let status = multipart_store(url)
            .abort_multipart("b", "kv/a", "up/1")
            .await
            .unwrap();
        assert_eq!(status, 204);
        let raw = seen.lock().await[0].clone();
        let (method, path, query, _headers, _body) = split_request(&raw);
        assert_eq!(method, "DELETE");
        assert_eq!(path, "/b/kv/a");
        assert_eq!(query, "uploadId=up%2F1");
        // Abort errors propagate for best-effort callers to ignore.
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        drop(l);
        assert!(multipart_store(format!("http://{addr}"))
            .abort_multipart("b", "k", "u")
            .await
            .is_err());
    }

    fn range_store(url: String) -> S3Store {
        S3Store::with_http_config(
            vec![url],
            "b",
            "us-east-1",
            creds(),
            HttpConfig {
                read_timeout: Duration::from_secs(2),
                ..HttpConfig::default()
            },
        )
    }

    fn resp_206(start: u64, end: u64, total: u64, body: &[u8]) -> Vec<u8> {
        let mut v = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{total}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        v.extend_from_slice(body);
        v
    }

    fn resp_200(body: &[u8]) -> Vec<u8> {
        let mut v =
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
        v.extend_from_slice(body);
        v
    }

    async fn one_shot_server(resp: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let _ = stream.write_all(&resp).await;
                drop(stream);
            }
        });
        format!("http://{addr}")
    }

    fn hex_xxh3(data: &[u8]) -> String {
        format!("{:016x}", xxhash_rust::xxh3::xxh3_64(data))
    }

    #[tokio::test]
    async fn range_206_streams_rows_gaps_signs_range_and_reuses_connection() {
        let body = b"23456789ABCD";
        let (url, seen) =
            spawn_capture_server(vec![resp_206(2, 13, 16, body), resp_206(2, 13, 16, body)]).await;
        let store = range_store(url);
        for _ in 0..2 {
            let mut b0 = [0u8; 4];
            let mut b1 = [0u8; 4];
            let rows = vec![
                RangeRowTarget {
                    abs_off: 2,
                    dst: &mut b0,
                },
                RangeRowTarget {
                    abs_off: 8,
                    dst: &mut b1,
                },
            ];
            let r = store
                .get_range_into(
                    "b",
                    "seg/n/aa/bb/100-inst-job-0.seg",
                    2,
                    13,
                    rows,
                    Duration::from_secs(2),
                )
                .await
                .unwrap();
            assert_eq!(r.status, 206);
            assert_eq!(r.bytes_read, 12);
            assert!(!r.range_ignored);
            assert_eq!(r.row_bytes, vec![4, 4]);
            assert_eq!(r.row_xxh3, vec![hex_xxh3(b"2345"), hex_xxh3(b"89AB")]);
        }
        // Both requests reused the single kept-alive connection and signed Range.
        let captured = seen.lock().await.clone();
        assert_eq!(captured.len(), 2);
        let (method, path, query, headers, _body) = split_request(&captured[0]);
        assert_eq!(method, "GET");
        assert_eq!(path, "/b/seg/n/aa/bb/100-inst-job-0.seg");
        assert!(query.is_empty());
        assert_eq!(headers.get("range").map(String::as_str), Some("bytes=2-13"));
        let parsed = sigv4::verify_request(
            &method,
            &path,
            &query,
            &headers,
            &[],
            &creds(),
            "us-east-1",
            sigv4::epoch_now(),
            300,
        )
        .expect("range request signature");
        assert!(parsed.signed_headers.iter().any(|h| h == "range"));
    }

    #[tokio::test]
    async fn range_200_ignored_skips_from_zero_and_large_gap() {
        let full = b"0123456789";
        let (url, _seen) = spawn_capture_server(vec![resp_200(full)]).await;
        let store = range_store(url);
        let mut a = [0u8; 2];
        let mut b = [0u8; 1];
        let rows = vec![
            RangeRowTarget {
                abs_off: 4,
                dst: &mut a,
            },
            RangeRowTarget {
                abs_off: 7,
                dst: &mut b,
            },
        ];
        let r = store
            .get_range_into("b", "seg/k", 4, 7, rows, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(r.status, 200);
        assert!(r.range_ignored);
        assert_eq!(r.bytes_read, 10);
        assert_eq!(r.row_bytes, vec![2, 1]);
        assert_eq!(r.row_xxh3, vec![hex_xxh3(b"45"), hex_xxh3(b"7")]);
        // Large object/gap: discard uses a fixed buffer, row near the end is
        // still written and hashed correctly.
        let big: Vec<u8> = (0..200_000usize).map(|i| (i % 251) as u8).collect();
        let (url2, _seen2) = spawn_capture_server(vec![resp_200(&big)]).await;
        let store2 = range_store(url2);
        let mut dst = [0u8; 100];
        let rows = vec![RangeRowTarget {
            abs_off: 199_900,
            dst: &mut dst,
        }];
        let r2 = store2
            .get_range_into("b", "seg/big", 0, 199_999, rows, Duration::from_secs(5))
            .await
            .unwrap();
        assert!(r2.range_ignored);
        assert_eq!(r2.bytes_read, 200_000);
        assert_eq!(&dst[..], &big[199_900..200_000]);
        assert_eq!(r2.row_xxh3, vec![hex_xxh3(&big[199_900..200_000])]);
    }

    #[tokio::test]
    async fn range_errors_416_mismatch_short_timeout_and_input_validation() {
        async fn run(
            resp: Vec<u8>,
            start: u64,
            end: u64,
            row_off: u64,
            row_len: usize,
            timeout: Duration,
        ) -> Result<RangeIntoResult, StoreError> {
            let url = one_shot_server(resp).await;
            let store = range_store(url);
            let mut buf = vec![0u8; row_len];
            let rows = vec![RangeRowTarget {
                abs_off: row_off,
                dst: &mut buf,
            }];
            store
                .get_range_into("b", "k", start, end, rows, timeout)
                .await
        }
        // Content-Range start/length mismatch.
        let body = b"23456789ABCD";
        let err = run(
            resp_206(0, 11, 16, body),
            2,
            13,
            2,
            4,
            Duration::from_secs(2),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, StoreError::VerifyHeader(_)), "{err:?}");
        // Content-Range total too small.
        let err = run(
            resp_206(2, 13, 10, body),
            2,
            13,
            2,
            4,
            Duration::from_secs(2),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, StoreError::VerifyHeader(_)), "{err:?}");
        // Content-Length does not match the requested range length.
        let bad_len =
            b"HTTP/1.1 206 Partial Content\r\nContent-Length: 11\r\nContent-Range: bytes 2-13/16\r\n\r\n23456789ABC"
                .to_vec();
        let err = run(bad_len, 2, 13, 2, 4, Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                StoreError::LengthMismatch {
                    expected: 12,
                    got: 11
                }
            ),
            "{err:?}"
        );
        // Missing Content-Range on 206.
        let mut no_cr = b"HTTP/1.1 206 Partial Content\r\nContent-Length: 12\r\n\r\n".to_vec();
        no_cr.extend_from_slice(body);
        let err = run(no_cr, 2, 13, 2, 4, Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::VerifyHeader(_)), "{err:?}");
        // 416 -> StoreError::Status.
        let resp = b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\n\r\n".to_vec();
        let err = run(resp, 2, 13, 2, 4, Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(
            matches!(err, StoreError::Status { status: 416, .. }),
            "{err:?}"
        );
        // Short body: declared 12 bytes, only 5 delivered before close.
        let mut short = b"HTTP/1.1 206 Partial Content\r\nContent-Length: 12\r\nContent-Range: bytes 2-13/16\r\n\r\n".to_vec();
        short.extend_from_slice(b"23456");
        let err = run(short, 2, 13, 2, 4, Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(
            matches!(err, StoreError::ShortBody { expected: 12, .. }),
            "{err:?}"
        );
        // 200 ignored but row extends past the returned body.
        let err = run(resp_200(b"0123"), 0, 9, 2, 4, Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::LengthMismatch { .. }), "{err:?}");
        // Timeout: server accepts and never replies.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        });
        let store = range_store(format!("http://{addr}"));
        let mut b = [0u8; 4];
        let rows = vec![RangeRowTarget {
            abs_off: 2,
            dst: &mut b,
        }];
        let err = store
            .get_range_into("b", "k", 2, 13, rows, Duration::from_millis(50))
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::Timeout(_)), "{err:?}");
        // Input validation errors happen before any network I/O.
        let store = range_store("http://127.0.0.1:1".into());
        let err = store
            .get_range_into("b", "k", 0, 3, Vec::new(), Duration::from_millis(50))
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::Http(_)), "{err:?}");
        let mut b0 = [0u8; 4];
        let rows = vec![RangeRowTarget {
            abs_off: 0,
            dst: &mut b0,
        }];
        let err = store
            .get_range_into("b", "k", 5, 3, rows, Duration::from_millis(50))
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::Http(_)), "{err:?}");
        let mut b0 = [0u8; 4];
        let rows = vec![RangeRowTarget {
            abs_off: 2,
            dst: &mut b0,
        }];
        let err = store
            .get_range_into("b", "k", 0, 3, rows, Duration::from_millis(50))
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::Http(_)), "{err:?}");
        let mut b0 = [0u8; 4];
        let mut b1 = [0u8; 4];
        let rows = vec![
            RangeRowTarget {
                abs_off: 3,
                dst: &mut b0,
            },
            RangeRowTarget {
                abs_off: 4,
                dst: &mut b1,
            },
        ];
        let err = store
            .get_range_into("b", "k", 0, 9, rows, Duration::from_millis(50))
            .await
            .unwrap_err();
        assert!(matches!(err, StoreError::Http(_)), "{err:?}");
    }

    #[tokio::test]
    async fn range_stale_pooled_connection_retries_fresh() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let c2 = count.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let n = c2.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let _ = stream.read(&mut buf).await;
                    let resp = resp_206(2, 9, 16, b"23456789");
                    let _ = stream.write_all(&resp).await;
                    if n == 0 {
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    } else {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                });
            }
        });
        let store = range_store(format!("http://{addr}"));
        async fn call(store: &S3Store) {
            let mut b = [0u8; 4];
            let rows = vec![RangeRowTarget {
                abs_off: 2,
                dst: &mut b,
            }];
            let r = store
                .get_range_into("b", "k", 2, 9, rows, Duration::from_secs(2))
                .await
                .unwrap();
            assert_eq!(r.row_bytes, vec![4]);
            assert_eq!(r.row_xxh3, vec![hex_xxh3(b"2345")]);
        }
        call(&store).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        call(&store).await;
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }
}
