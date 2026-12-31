use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use md5::{Digest, Md5};
use serde::Deserialize;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::endpoints::{
    normalize_authority, EndpointLease, EndpointSet, EpEvent, Mode, ProbeErr, Prober, Timing,
};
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
    /// Request bytes may have been written but no usable response arrived.
    /// Callers must treat the operation as possibly applied.
    #[error("request outcome uncertain: {0}")]
    Uncertain(String),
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

pub(crate) struct PooledConn {
    stream: TcpStream,
    idle_since: std::time::Instant,
}

pub struct HttpClient {
    pool: std::sync::Mutex<BTreeMap<String, Vec<PooledConn>>>,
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
            pool: std::sync::Mutex::new(BTreeMap::new()),
            config,
        }
    }

    pub fn config(&self) -> &HttpConfig {
        &self.config
    }

    /// Drop every idle connection to one endpoint (DP-06: called when an
    /// endpoint is ejected so stale sockets cannot be reused on recovery).
    pub fn clear_pool(&self, authority: &str) {
        let mut pool = self.pool.lock().unwrap_or_else(|p| p.into_inner());
        pool.remove(authority);
    }

    pub fn clear_all_pools(&self) {
        let mut pool = self.pool.lock().unwrap_or_else(|p| p.into_inner());
        pool.clear();
    }

    pub(crate) async fn pop_pooled(&self, authority: &str) -> Option<TcpStream> {
        let now = std::time::Instant::now();
        let mut pool = self.pool.lock().unwrap_or_else(|p| p.into_inner());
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

    pub(crate) async fn return_pooled(&self, authority: &str, stream: TcpStream) {
        self.return_pooled_lowat(authority, stream, 1).await;
    }

    /// Return a connection to the pool; a connection whose SO_RCVLOWAT was not
    /// reset to 1 must be closed instead (DP-12: otherwise small responses
    /// become unreadable on reuse).
    pub(crate) async fn return_pooled_lowat(
        &self,
        authority: &str,
        stream: TcpStream,
        lowat: usize,
    ) {
        if lowat != 1 {
            // Never pool a connection with a non-default low-water mark.
            return;
        }
        if self.config.max_idle_per_host == 0 {
            return;
        }
        let mut pool = self.pool.lock().unwrap_or_else(|p| p.into_inner());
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

    pub(crate) async fn acquire(
        &self,
        authority: &str,
        force_fresh: bool,
    ) -> Result<(TcpStream, bool), HttpError> {
        if !force_fresh {
            // Ask the kernel directly: a kept-alive connection closed by the
            // server while idle has FIN pending before any bytes are written.
            // Discard such sockets before sending the next request.
            while let Some(s) = self.pop_pooled(authority).await {
                if pooled_conn_alive(&s) {
                    return Ok((s, true));
                }
            }
        }
        Ok((self.connect(authority).await?, false))
    }

    pub(crate) async fn write_request(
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
        let safe = retry_safe_method(method);
        let mut last_err: Option<HttpError> = None;
        let mut force_fresh = false;
        for attempt in 0..2 {
            let (mut stream, from_pool) = self.acquire(authority, force_fresh).await?;

            if let Err(e) = self.write_request(&mut stream, &head, body).await {
                let e = if safe { e } else { post_write_error(e) };
                if safe && from_pool && attempt == 0 && retryable_stale_error(&e) {
                    force_fresh = true;
                    last_err = Some(e);
                    continue;
                }
                return Err(e);
            }
            match read_response(
                &mut stream,
                method == "HEAD",
                self.config.read_timeout,
                want_headers,
                max_body,
            )
            .await
            {
                Ok(resp) => {
                    if resp.reusable {
                        self.return_pooled(authority, stream).await;
                    }
                    return Ok(resp);
                }
                Err(e) => {
                    let e = if safe { e } else { post_write_error(e) };
                    if safe && from_pool && attempt == 0 && retryable_stale_error(&e) {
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
        let can_retry = retry_safe_method(method) && !rdma_requested;
        let must_uncertain = rdma_requested || !retry_safe_method(method);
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
                    let e = if must_uncertain {
                        post_write_error(e)
                    } else {
                        e
                    };
                    // RDMA requests and non-idempotent methods are never
                    // transparently replayed after the request may have been
                    // written.
                    if can_retry && from_pool && attempt == 0 && retryable_stale_error(&e) {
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

pub(crate) fn build_head(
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

/// Only GET/HEAD are safe to transparently replay on a stale pooled socket.
pub(crate) fn retry_safe_method(method: &str) -> bool {
    matches!(method, "GET" | "HEAD")
}

/// Map a post-write failure with unknown server outcome to the typed
/// uncertainty error. Protocol/verification errors are responses, not
/// uncertainty, and are preserved.
fn post_write_error(e: HttpError) -> HttpError {
    match e {
        HttpError::Io(_) | HttpError::Timeout(_) | HttpError::ShortBody { got: 0, .. } => {
            HttpError::Uncertain(e.to_string())
        }
        other => other,
    }
}

fn pooled_conn_alive(stream: &TcpStream) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let fd = stream.as_raw_fd();
        let mut b = [0u8; 1];
        // SAFETY: fd is a valid socket and b is a valid single-byte buffer.
        let r = unsafe {
            libc::recv(
                fd,
                b.as_mut_ptr() as *mut libc::c_void,
                1,
                libc::MSG_PEEK | libc::MSG_DONTWAIT,
            )
        };
        if r == 0 {
            return false;
        }
        if r < 0 {
            let err = std::io::Error::last_os_error();
            return err.kind() == std::io::ErrorKind::WouldBlock;
        }
        // Unexpected unread bytes on an idle connection: desynced, discard.
        false
    }
    #[cfg(not(unix))]
    {
        let _ = stream;
        true
    }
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

async fn read_timeout<S: AsyncRead + Unpin>(
    stream: &mut S,
    buf: &mut [u8],
    timeout: Duration,
) -> Result<usize, HttpError> {
    match tokio::time::timeout(timeout, stream.read(buf)).await {
        Ok(Ok(n)) => Ok(n),
        Ok(Err(e)) => Err(HttpError::Io(e.to_string())),
        Err(_) => Err(HttpError::Timeout("read timeout".into())),
    }
}

pub(crate) struct HeadRead {
    /// The single header/prefix read buffer; bytes after `body_start` are the
    /// beginning of the response body (copied directly into dst by
    /// `perform_into`, avoiding an extra prefix Vec allocation).
    pub(crate) buf: Vec<u8>,
    /// End of the HTTP head including the terminating CRLFCRLF.
    pub(crate) header_len: usize,
    pub(crate) body_start: usize,
}

pub(crate) async fn read_head<S: AsyncRead + Unpin>(
    stream: &mut S,
    timeout: Duration,
) -> Result<HeadRead, HttpError> {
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

pub(crate) fn raw_header_value<'a>(
    headers: &'a [httparse::Header<'a>],
    name: &str,
) -> Option<&'a [u8]> {
    raw_header(headers, name).map(trim_http_ws)
}

pub(crate) fn raw_header_str<'a>(
    headers: &'a [httparse::Header<'a>],
    name: &str,
) -> Option<&'a str> {
    raw_header(headers, name)
        .and_then(|v| std::str::from_utf8(v).ok())
        .map(str::trim)
}

pub(crate) fn contains_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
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

pub(crate) fn validate_kv_headers(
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

pub(crate) fn headers_request_close(raw: &[httparse::Header<'_>]) -> bool {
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

async fn perform_into<S: AsyncRead + Unpin>(
    stream: &mut S,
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
            // Treat explicit RDMA declines even without x-amz-rdma-reply:
            // 501 / S3 NotImplemented (and 405) are server refusals of the
            // RDMA request, not uncertain in-flight transfers.
            let code_text = String::from_utf8_lossy(&error_body);
            let declined_by_code = rdma_requested
                && (status == 501
                    || status == 405
                    || code_text.contains("<Code>NotImplemented</Code>")
                    || code_text.contains("<Code>XNotImplemented</Code>"));
            let resp = IntoResponse {
                status,
                headers,
                error_body,
                bytes_read: 0,
                xxh3: String::new(),
                rdma: false,
                rdma_fallback: false,
                rdma_declined: rdma_declined || declined_by_code,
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

struct RangeBody<'a, S: AsyncRead + Unpin> {
    stream: &'a mut S,
    prefix: &'a [u8],
    prefix_pos: usize,
    remaining: usize,
    expected: usize,
    got: usize,
    timeout: Duration,
}

impl<'a, S: AsyncRead + Unpin> RangeBody<'a, S> {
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

pub(crate) fn parse_content_range(v: &str) -> Option<(u64, u64, Option<u64>)> {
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

async fn perform_range<S: AsyncRead + Unpin>(
    stream: &mut S,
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

async fn read_response<S: AsyncRead + Unpin>(
    stream: &mut S,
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
    let success_status = (200..300).contains(&status);
    // apply the max_body cap only to successful bodies. Error responses keep
    // their status reachable with a bounded body prefix (e.g. S3 404 XML > 64
    // bytes for recovery probes); oversized error connections are not pooled.
    if success_status && expected > max_body {
        return Err(HttpError::TooLarge(expected));
    }
    let read_len = if expected > max_body {
        max_body
    } else {
        expected
    };
    let reusable = reusable && expected <= max_body;
    let body_start = header_len;
    let have = buf.len().saturating_sub(body_start);
    body = Vec::with_capacity(read_len);
    if have >= read_len {
        body.extend_from_slice(&buf[body_start..body_start + read_len]);
    } else {
        body.extend_from_slice(&buf[body_start..]);
        let filled = body.len();
        body.resize(read_len, 0);
        let mut got = filled;
        while got < read_len {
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
        HttpError::Uncertain(s) => StoreError::Uncertain(s),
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
            // Pre-send connect failures (refused/timeout connecting) never sent
            // the request bytes, so they are certain and may fail over.
            let pre_send_connect = match &store {
                StoreError::Http(m) => {
                    let lm = m.to_ascii_lowercase();
                    lm.contains("connect") || lm.contains("refused") || lm.contains("unreachable")
                }
                _ => false,
            };
            let uncertain = rdma_attempted
                && !pre_send_connect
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
fn now_ms_common() -> u64 {
    crate::clock::now_ms()
}

fn note_store_err(lease: &Option<EndpointLease>, idx: usize, start_ms: u64, e: &StoreError) {
    let Some(l) = lease else { return };
    let set = l.set();
    let now = now_ms_common();
    match e {
        StoreError::Http(m) if m.to_ascii_lowercase().contains("connect") => {
            set.on_connect_fail(idx, now, probe_err(m) == ProbeErr::Refused)
        }
        _ => set.on_idle(idx, start_ms, now, true),
    }
}

fn probe_err(msg: &str) -> ProbeErr {
    if msg.to_ascii_lowercase().contains("refused")
        || msg.to_ascii_lowercase().contains("unreachable")
    {
        ProbeErr::Refused
    } else {
        ProbeErr::NoReply
    }
}

struct S3Prober {
    s3: std::sync::Weak<S3Store>,
}

#[async_trait]
impl Prober for S3Prober {
    async fn probe(&self, authority: &str, get: bool) -> Result<u16, ProbeErr> {
        let Some(s3) = self.s3.upgrade() else {
            return Err(ProbeErr::NoReply);
        };
        s3.probe_endpoint(authority, get).await
    }
}

pub struct S3Store {
    pub(crate) client: Arc<HttpClient>,
    pub(crate) endpoints: Vec<String>,
    region: String,
    /// Mutable credential state: credential rotation updates this in place so
    /// the HTTP pool and EndpointSet ejection state survive reloads (DP-06 E7).
    creds: std::sync::RwLock<Credentials>,
    cred_gen: AtomicU64,
    rr: AtomicUsize,
    pub(crate) request_timeout: Option<Duration>,
    /// Cached SigV4 signing key for the current amz date.
    sign_key_cache: std::sync::Mutex<Option<(String, [u8; 32])>>,
    endpoint_set: std::sync::Mutex<Option<Arc<EndpointSet>>>,
    probe_target: std::sync::Mutex<Option<(String, String)>>,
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
            creds: std::sync::RwLock::new(creds),
            cred_gen: AtomicU64::new(1),
            rr: AtomicUsize::new(0),
            request_timeout,
            sign_key_cache: std::sync::Mutex::new(None),
            endpoint_set: std::sync::Mutex::new(None),
            probe_target: std::sync::Mutex::new(None),
        }
    }

    /// Install DP-06 endpoint health on this store. Requires the store to be
    /// in an Arc because the recovery prober holds a weak reference to it.
    /// `recovery_get` selects GET (engine) vs HEAD (kvcat) recovery probes.
    pub fn install_endpoint_health(self: &Arc<Self>, mode: Mode, recovery_get: bool) {
        self.install_endpoint_health_with(mode, recovery_get, None);
    }

    /// Like `install_endpoint_health`, with an optional extra event hook
    /// (engine read executor). Pool-clear callbacks run in the hook, outside
    /// any EndpointSet lock.
    pub fn install_endpoint_health_with(
        self: &Arc<Self>,
        mode: Mode,
        recovery_get: bool,
        extra_hook: Option<super::endpoints::Hook>,
    ) {
        let client = self.client.clone();
        let endpoints = self.endpoints.clone();
        let hook = move |ev: EpEvent| {
            match ev {
                EpEvent::Ejected(i) => {
                    if let Some(ep) = endpoints.get(i) {
                        client.clear_pool(normalize_authority(ep));
                    }
                }
                EpEvent::AllDown => client.clear_all_pools(),
                _ => {}
            }
            if let Some(extra) = &extra_hook {
                extra(ev);
            }
        };
        let prober = Arc::new(S3Prober {
            s3: Arc::downgrade(self),
        });
        let set = EndpointSet::with_timing(
            &self.endpoints,
            mode,
            prober,
            Box::new(hook),
            Timing::design(),
            recovery_get,
        );
        *self.endpoint_set.lock().unwrap_or_else(|p| p.into_inner()) = Some(set);
    }

    pub fn set_probe_target(&self, bucket: impl Into<String>, key: impl Into<String>) {
        *self.probe_target.lock().unwrap_or_else(|p| p.into_inner()) =
            Some((bucket.into(), key.into()));
    }

    pub fn endpoint_set(&self) -> Option<Arc<EndpointSet>> {
        self.endpoint_set
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn pick_endpoint(
        &self,
        avoid: Option<usize>,
    ) -> Option<(usize, String, Option<EndpointLease>)> {
        let set = self
            .endpoint_set
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(set) = set {
            let lease = set.pick(avoid)?;
            let idx = lease.index();
            let ep = self.endpoints.get(idx)?.trim_end_matches('/').to_string();
            Some((idx, ep, Some(lease)))
        } else {
            if self.endpoints.is_empty() {
                return None;
            }
            let n = self.endpoints.len();
            let i = self.rr.fetch_add(1, Ordering::Relaxed) % n;
            Some((i, self.endpoints[i].trim_end_matches('/').to_string(), None))
        }
    }

    /// Signed single-endpoint probe used by DP-06 recovery (engine GET must
    /// return 200 with a 16-byte body; HEAD accepts 200/404 as alive).
    pub(crate) async fn probe_endpoint(&self, authority: &str, get: bool) -> Result<u16, ProbeErr> {
        let (bucket, key) = match self
            .probe_target
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
        {
            Some(v) => v,
            None => return Err(ProbeErr::NoReply),
        };
        let raw_path = format!("/{}/{}", bucket, key);
        let endpoint = format!("http://{}", authority);
        if !get {
            let extra = BTreeMap::new();
            let headers = self.signed_headers("HEAD", &raw_path, "", &endpoint, extra);
            let encoded = sigv4::canonical_uri(&raw_path);
            let fut = self
                .client
                .request_parts_inner("HEAD", authority, &encoded, "", &headers, None, false, 64);
            let r = await_http(Some(Duration::from_millis(350)), fut).await;
            return match r {
                Ok(resp) => Ok(resp.status),
                Err(StoreError::Http(m)) => Err(probe_err(&m)),
                Err(_) => Err(ProbeErr::NoReply),
            };
        }
        // Recovery GET, with PUT-then-GET when the probe object is missing.
        let get_once = || async {
            let extra = BTreeMap::new();
            let headers = self.signed_headers("GET", &raw_path, "", &endpoint, extra);
            let encoded = sigv4::canonical_uri(&raw_path);
            let fut = self
                .client
                .request_parts_inner("GET", authority, &encoded, "", &headers, None, false, 64);
            await_http(Some(Duration::from_millis(350)), fut).await
        };
        let r = match get_once().await {
            Ok(resp) => resp,
            Err(StoreError::Http(m)) => return Err(probe_err(&m)),
            Err(_) => return Err(ProbeErr::NoReply),
        };
        if r.status == 404 {
            let body = b"kvs3-probe-00001";
            let extra = BTreeMap::new();
            let headers = self.signed_headers("PUT", &raw_path, "", &endpoint, extra);
            let encoded = sigv4::canonical_uri(&raw_path);
            let fut = self.client.request_parts_inner(
                "PUT",
                authority,
                &encoded,
                "",
                &headers,
                Some(body),
                false,
                64,
            );
            let put = await_http(Some(Duration::from_millis(350)), fut).await;
            match put {
                Ok(p) if (200..300).contains(&p.status) => {
                    let r2 = match get_once().await {
                        Ok(resp) => resp,
                        Err(StoreError::Http(m)) => return Err(probe_err(&m)),
                        Err(_) => return Err(ProbeErr::NoReply),
                    };
                    if r2.status == 200 {
                        return if r2.body.len() == 16 {
                            Ok(200)
                        } else {
                            Err(ProbeErr::NoReply)
                        };
                    }
                    return Ok(r2.status);
                }
                Ok(p) => return Ok(p.status),
                Err(StoreError::Http(m)) => return Err(probe_err(&m)),
                Err(_) => return Err(ProbeErr::NoReply),
            }
        }
        if r.status == 200 {
            if r.body.len() == 16 {
                Ok(200)
            } else {
                Err(ProbeErr::NoReply)
            }
        } else {
            Ok(r.status)
        }
    }

    fn cached_sign_key(&self, date: &str, service: &str, secret: &str) -> [u8; 32] {
        let mut cache = self
            .sign_key_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some((cached_date, key)) = cache.as_ref() {
            if cached_date == date {
                return *key;
            }
        }
        let key = sigv4::signing_key_array(secret, date, &self.region, service);
        *cache = Some((date.to_string(), key));
        key
    }

    /// Rotate credentials in place, preserving the HTTP connection pool and
    /// endpoint health/ejection state. Returns the new credential generation.
    pub fn set_credentials(&self, creds: Credentials) -> u64 {
        *self.creds.write().unwrap_or_else(|p| p.into_inner()) = creds;
        *self
            .sign_key_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
        self.cred_gen.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn credential_generation(&self) -> u64 {
        self.cred_gen.load(Ordering::Acquire)
    }

    pub fn http_config(&self) -> &HttpConfig {
        self.client.config()
    }

    pub(crate) fn signed_headers(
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
        let creds = self.creds.read().unwrap_or_else(|p| p.into_inner());
        let key = self.cached_sign_key(&amz[..8], "s3", &creds.secret_access_key);
        sigv4::sign_request_with_key(
            method,
            raw_path,
            query,
            &mut headers,
            "UNSIGNED-PAYLOAD",
            &creds,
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
        self.send_raw_opts_retry(
            method,
            raw_path,
            query,
            extra,
            body,
            want_headers,
            max_body,
            timeout,
            false,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_raw_opts_retry(
        &self,
        method: &str,
        raw_path: &str,
        query: &str,
        extra: BTreeMap<String, String>,
        body: Option<&[u8]>,
        want_headers: bool,
        max_body: usize,
        timeout: Option<Duration>,
        opt_in_retry: bool,
    ) -> Result<ParsedResponse, StoreError> {
        let encoded = sigv4::canonical_uri(raw_path);
        let mut last_err = None;
        let mut last_resp: Option<ParsedResponse> = None;
        let attempts = self.endpoints.len();
        let mut avoid: Option<usize> = None;
        let idempotent = retry_safe_method(method);
        for _ in 0..attempts {
            let Some((idx, endpoint, lease)) = self.pick_endpoint(avoid) else {
                break;
            };
            let authority = endpoint.strip_prefix("http://").unwrap_or(&endpoint);
            let headers = self.signed_headers(method, raw_path, query, &endpoint, extra.clone());
            let start = now_ms_common();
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
            match &res {
                Ok(resp) => {
                    if let Some(lease) = &lease {
                        lease.set().on_status(idx, resp.status, now_ms_common());
                    }
                }
                Err(e) => note_store_err(&lease, idx, start, e),
            }
            drop(lease);
            match res {
                Ok(resp) => {
                    // DP-06 #7: GET/HEAD/LIST may switch endpoints after any
                    // failure status too (not only transport errors).
                    if idempotent && !(200..300).contains(&resp.status) {
                        last_resp = Some(resp);
                        avoid = Some(idx);
                        continue;
                    }
                    return Ok(resp);
                }
                Err(e) => {
                    // Non-idempotent requests may only fail over when the
                    // failure happened before request bytes were written
                    // (connect/acquire). Opt-in callers (same-key kv PUT)
                    // may retry across endpoints.
                    if !idempotent && !opt_in_retry {
                        let pre_send = matches!(
                            &e,
                            StoreError::Http(m)
                                if m.to_ascii_lowercase().contains("connect")
                        );
                        if !pre_send {
                            return Err(e);
                        }
                    }
                    last_err = Some(e);
                    avoid = Some(idx);
                }
            }
        }
        if let Some(resp) = last_resp {
            return Ok(resp);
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
        self.get_into_rdma_deadline(bucket, key, spec, dst, rdma, None)
            .await
    }

    /// Like `get_into_rdma`, with an optional hard deadline enforced inside
    /// the endpoint failover loop. Per-attempt timeout is split across the
    /// remaining endpoints so a blackholed first endpoint leaves budget for
    /// the next one before the object deadline (DP-06 #7 / DP-05).
    pub async fn get_into_rdma_deadline(
        &self,
        bucket: &str,
        key: &str,
        spec: &GetSpec<'_>,
        dst: &mut [u8],
        rdma: Option<&RdmaHeaders>,
        deadline: Option<std::time::Instant>,
    ) -> GetIntoOutcome {
        let raw_path = format!("/{bucket}/{key}");
        let encoded = sigv4::canonical_uri(&raw_path);
        let mut last_outcome: Option<GetIntoOutcome> = None;
        let attempts = self.endpoints.len();
        let mut avoid: Option<usize> = None;
        for attempt_idx in 0..attempts {
            let remaining_eps = (attempts - attempt_idx).max(1) as u32;
            let mut timeout = self
                .request_timeout
                .map(|t| t / remaining_eps)
                .unwrap_or(Duration::from_secs(3600));
            if let Some(dl) = deadline {
                let rem = dl.saturating_duration_since(std::time::Instant::now());
                if rem.is_zero() {
                    return last_outcome.unwrap_or_else(|| GetIntoOutcome {
                        result: Err(StoreError::Timeout("get_into deadline".into())),
                        uncertain: rdma.is_some(),
                        rdma_attempted: rdma.is_some(),
                        rdma_fallback: false,
                    });
                }
                let slice = rem / remaining_eps;
                timeout = timeout.min(if slice.is_zero() { rem } else { slice });
            }
            if timeout.is_zero() {
                timeout = Duration::from_millis(1);
            }
            let Some((idx, endpoint, lease)) = self.pick_endpoint(avoid) else {
                break;
            };
            let mut extra = BTreeMap::new();
            if let Some(h) = rdma {
                extra.insert("x-rustfs-nixl-agent".to_string(), h.agent.clone());
                extra.insert("x-rustfs-nixl-metadata".to_string(), h.metadata.clone());
                extra.insert("x-rustfs-nixl-buffer".to_string(), h.buffer.clone());
            }
            let headers = self.signed_headers("GET", &raw_path, "", &endpoint, extra);
            let authority = endpoint.strip_prefix("http://").unwrap_or(&endpoint);
            let start = now_ms_common();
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
            let res = await_http(Some(timeout), fut).await;
            match &res {
                Ok(r) => {
                    if let Some(lease) = &lease {
                        let set = lease.set();
                        if r.status >= 500 {
                            set.on_status(idx, r.status, now_ms_common());
                        } else {
                            set.on_success(idx, now_ms_common());
                        }
                    }
                }
                Err(e) => note_store_err(&lease, idx, start, e),
            }
            drop(lease);
            let outcome = classify_rdma_outcome(res, rdma.is_some());
            if outcome.uncertain {
                // A native transfer may still land in dst; do not fail over to
                // another endpoint and overwrite a racing slot.
                return outcome;
            }
            if let Ok(resp) = &outcome.result {
                if (200..300).contains(&resp.status) {
                    return outcome;
                }
            }
            last_outcome = Some(outcome);
            avoid = Some(idx);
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
        let mut avoid: Option<usize> = None;
        for _ in 0..attempts {
            let Some((idx, endpoint, lease)) = self.pick_endpoint(avoid) else {
                break;
            };
            let authority = endpoint.strip_prefix("http://").unwrap_or(&endpoint);
            let mut extra = BTreeMap::new();
            extra.insert("range".to_string(), format!("bytes={start}-{end}"));
            let headers = self.signed_headers("GET", &raw_path, "", &endpoint, extra);
            let start_ms = now_ms_common();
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
                Ok(Ok(r)) => {
                    if let Some(lease) = &lease {
                        lease.set().on_status(idx, r.status, now_ms_common());
                    }
                    drop(lease);
                    return Ok(r);
                }
                Ok(Err(e)) => {
                    if let Some(lease) = &lease {
                        let set = lease.set();
                        match &e {
                            HttpError::Connect(m) => set.on_connect_fail(
                                idx,
                                now_ms_common(),
                                probe_err(m) == ProbeErr::Refused,
                            ),
                            _ => set.on_idle(idx, start_ms, now_ms_common(), true),
                        }
                    }
                    http_err_to_store(e)
                }
                Err(_) => {
                    if let Some(lease) = &lease {
                        lease.set().on_idle(idx, start_ms, now_ms_common(), true);
                    }
                    StoreError::Timeout(format!("range get timeout after {}ms", total.as_millis()))
                }
            };
            drop(lease);
            last_err = Some(res);
            avoid = Some(idx);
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
        let Some((idx, endpoint, lease)) = self.pick_endpoint(None) else {
            return Err(StoreError::Http("no endpoint".into()));
        };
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
        let start_ms = now_ms_common();
        let resp = match await_http(self.request_timeout, fut).await {
            Ok(r) => {
                if let Some(l) = &lease {
                    l.set().on_status(idx, r.status, now_ms_common());
                }
                r
            }
            Err(e) => {
                note_store_err(&lease, idx, start_ms, &e);
                return Ok(super::UploadPartRdmaResult::Uncertain {
                    reason: e.to_string(),
                });
            }
        };
        drop(lease);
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

impl S3Store {
    /// AV-02 conditional PUT primitive. Sends exactly one precondition header
    /// (If-Match or If-None-Match: *) and maps responses per the contract;
    /// never degrades to an unconditional write.
    #[allow(clippy::too_many_arguments)]
    async fn cond_put(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
        if_match: Option<&str>,
        if_absent: bool,
        opts: &super::CallOpts,
    ) -> Result<super::CondPut, StoreError> {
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
        if let Some(etag) = if_match {
            extra.insert("if-match".into(), etag.to_string());
        }
        if if_absent {
            extra.insert("if-none-match".into(), "*".into());
        }
        let raw_path = format!("/{bucket}/{key}");
        let parsed = self
            .send_raw_opts(
                "PUT",
                &raw_path,
                "",
                extra,
                Some(body),
                true,
                opts.max_body,
                opts.timeout,
            )
            .await?;
        let code_from_body = || {
            let text = String::from_utf8_lossy(&parsed.body);
            text.find("<Code>")
                .and_then(|s| {
                    let rest = &text[s + 6..];
                    rest.find("</Code>").map(|e| rest[..e].trim().to_string())
                })
                .unwrap_or_default()
        };
        match parsed.status {
            200 | 201 | 204 => {
                let etag = parsed
                    .headers
                    .get("etag")
                    .or(parsed.etag.as_ref())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                match etag {
                    Some(etag) => Ok(super::CondPut::Written { etag }),
                    // Without an ETag the result is unknown: do not guess with
                    // a follow-up HEAD (it may see another writer's ETag).
                    None => Err(StoreError::Status {
                        status: parsed.status,
                        code: "missing_etag".into(),
                    }),
                }
            }
            412 => Ok(super::CondPut::Conflict),
            404 if if_match.is_some() => {
                let code = code_from_body();
                if code.is_empty() || code.eq_ignore_ascii_case("NoSuchKey") {
                    Ok(super::CondPut::Missing)
                } else {
                    Err(StoreError::Status { status: 404, code })
                }
            }
            501 => Err(StoreError::Unsupported(format!(
                "conditional PUT status 501 {}",
                code_from_body()
            ))),
            other => {
                let code = code_from_body();
                if code.eq_ignore_ascii_case("NotImplemented")
                    || code.eq_ignore_ascii_case("NotSupported")
                {
                    return Err(StoreError::Unsupported(format!(
                        "conditional PUT {other} {code}"
                    )));
                }
                Err(StoreError::Status {
                    status: other,
                    code,
                })
            }
        }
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
            .send_raw_opts_retry(
                "PUT",
                &raw_path,
                "",
                extra,
                Some(body),
                false,
                opts.max_body,
                opts.timeout,
                true,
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
        let opts = super::CallOpts::default();
        match self
            .cond_put(bucket, key, body, meta, if_match, false, &opts)
            .await?
        {
            super::CondPut::Written { etag } => Ok(PutObjectResult {
                status: 200,
                etag: Some(etag),
            }),
            super::CondPut::Conflict => Ok(PutObjectResult {
                status: 412,
                etag: None,
            }),
            super::CondPut::Missing => Ok(PutObjectResult {
                status: 404,
                etag: None,
            }),
        }
    }

    async fn put_if_match(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
        etag: &str,
        opts: &super::CallOpts,
    ) -> Result<super::CondPut, StoreError> {
        self.cond_put(bucket, key, body, meta, Some(etag), false, opts)
            .await
    }

    async fn put_if_absent(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
        opts: &super::CallOpts,
    ) -> Result<super::CondPut, StoreError> {
        self.cond_put(bucket, key, body, meta, None, true, opts)
            .await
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

    async fn delete_objects_opts(
        &self,
        bucket: &str,
        keys: &[String],
        opts: &super::CallOpts,
    ) -> Result<DeleteResult, StoreError> {
        let Some((signed_at, valid_s)) = opts.sign_window else {
            return self.delete_objects(bucket, keys).await;
        };
        let now = sigv4::epoch_now();
        if now > signed_at.saturating_add(valid_s as u64) {
            return Ok(DeleteResult {
                status: 403,
                deleted: vec![],
                errors: vec![],
            });
        }
        let mut xml = String::from("<Delete>");
        for k in keys {
            xml.push_str("<Object><Key>");
            xml.push_str(&xml_escape(k));
            xml.push_str("</Key></Object>");
        }
        xml.push_str("</Delete>");
        let body = xml.into_bytes();
        let digest = Md5::digest(&body);
        let mut headers = BTreeMap::new();
        headers.insert("content-type".into(), "application/xml".into());
        headers.insert(
            "content-md5".into(),
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, digest),
        );
        let raw_path = format!("/{bucket}");
        let encoded = sigv4::canonical_uri(&raw_path);
        let Some((_idx, endpoint, _lease)) = self.pick_endpoint(None) else {
            return Err(StoreError::Http("no endpoint".into()));
        };
        let authority = endpoint.strip_prefix("http://").unwrap_or(&endpoint);
        headers.insert("host".into(), authority.to_string());
        let query = {
            let creds = self.creds.read().unwrap_or_else(|p| p.into_inner());
            sigv4::presign_query(
                "POST",
                &raw_path,
                "delete=",
                authority,
                &creds,
                &self.region,
                "s3",
                signed_at,
                valid_s,
            )
            .map_err(|e| StoreError::Http(e.to_string()))?
        };
        let fut = self.client.request_parts_inner(
            "POST",
            authority,
            &encoded,
            &query,
            &headers,
            Some(&body),
            true,
            opts.max_body,
        );
        let resp = await_http(opts.timeout.or(self.request_timeout), fut).await?;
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

/// Fuzz-only entry points exposing the private HTTP/1.1 and XML parsers.
/// Not compiled into normal builds; cargo-fuzz passes `--cfg fuzzing`.
#[cfg(fuzzing)]
pub mod fuzz_api {
    use super::*;

    pub const FUZZ_TIMEOUT: Duration = Duration::from_secs(2);

    #[derive(Debug)]
    pub struct BufferedResponse {
        pub status: u16,
        pub headers: BTreeMap<String, String>,
        pub etag: Option<String>,
        pub body: Vec<u8>,
        pub reusable: bool,
    }

    pub async fn read_response<S: AsyncRead + Unpin>(
        stream: &mut S,
        is_head: bool,
        want_headers: bool,
        max_body: usize,
    ) -> Result<BufferedResponse, HttpError> {
        let r = super::read_response(stream, is_head, FUZZ_TIMEOUT, want_headers, max_body).await?;
        Ok(BufferedResponse {
            status: r.status,
            headers: r.headers,
            etag: r.etag,
            body: r.body,
            reusable: r.reusable,
        })
    }

    #[derive(Debug)]
    pub struct IntoOutcome {
        pub status: u16,
        pub error_body_len: usize,
        pub bytes_read: usize,
        pub xxh3: String,
        pub rdma: bool,
        pub rdma_fallback: bool,
        pub rdma_declined: bool,
        pub reusable: bool,
    }

    pub async fn perform_into<S: AsyncRead + Unpin>(
        stream: &mut S,
        expected_len: usize,
        rdma_requested: bool,
        dst: &mut [u8],
    ) -> Result<IntoOutcome, HttpError> {
        let spec = GetSpec {
            expected_len,
            ns_id: "ns",
            key_id: "k",
            parent: "-",
            mac_key: None,
        };
        let head = super::read_head(stream, FUZZ_TIMEOUT).await?;
        let (resp, reusable) =
            super::perform_into(stream, head, &spec, dst, FUZZ_TIMEOUT, rdma_requested).await?;
        Ok(IntoOutcome {
            status: resp.status,
            error_body_len: resp.error_body.len(),
            bytes_read: resp.bytes_read,
            xxh3: resp.xxh3,
            rdma: resp.rdma,
            rdma_fallback: resp.rdma_fallback,
            rdma_declined: resp.rdma_declined,
            reusable,
        })
    }

    pub async fn perform_range<S: AsyncRead + Unpin>(
        stream: &mut S,
        req_start: u64,
        req_end: u64,
        rows: &mut [RangeRowTarget<'_>],
    ) -> Result<(RangeIntoResult, bool), HttpError> {
        let head = super::read_head(stream, FUZZ_TIMEOUT).await?;
        super::perform_range(stream, head, req_start, req_end, rows, FUZZ_TIMEOUT).await
    }

    pub fn parse_delete(body: &[u8]) -> (Vec<String>, Vec<(String, String)>) {
        let mut deleted = Vec::new();
        let mut errors = Vec::new();
        super::parse_delete_result(body, &mut deleted, &mut errors);
        let errs = errors.into_iter().map(|e| (e.key, e.code)).collect();
        (deleted, errs)
    }

    pub type ListEntryOut = (String, u64, String, Option<u64>);

    pub fn parse_list(body: &[u8]) -> Result<(Option<String>, Vec<ListEntryOut>), String> {
        let xml = String::from_utf8_lossy(body);
        let parsed: XmlList = quick_xml::de::from_str(&xml).map_err(|e| e.to_string())?;
        let entries = parsed
            .contents
            .into_iter()
            .map(|c| {
                let last_modified = c.last_modified.as_deref().and_then(parse_last_modified_ms);
                (
                    c.key,
                    c.size.unwrap_or(0),
                    c.etag.unwrap_or_default().trim_matches('"').to_string(),
                    last_modified,
                )
            })
            .collect();
        Ok((parsed.next_token.filter(|s| !s.is_empty()), entries))
    }

    pub fn parse_upload_id(body: &[u8]) -> Option<String> {
        super::parse_upload_id(body)
    }

    pub fn parse_content_range(v: &str) -> Option<(u64, u64, Option<u64>)> {
        super::parse_content_range(v)
    }

    pub fn parse_last_modified_ms(v: &str) -> Option<u64> {
        super::parse_last_modified_ms(v)
    }

    pub fn parse_url(url: &str) -> Result<(String, String, String), HttpError> {
        super::parse_url(url)
    }

    pub fn xxh3_hex(data: &[u8]) -> String {
        format!("{:016x}", xxhash_rust::xxh3::xxh3_64(data))
    }
}

#[cfg(test)]
#[path = "../tests/s3_http1.rs"]
mod tests;
