//! New GET path: resumable RowSink, retry classification and streaming
//! receive loop (DP-05, DP-06, DP-12).
//!
//! The old `http1::get_into` path stays untouched for `read_exec=v1`.

use std::collections::BTreeMap;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::net::TcpStream;

use super::endpoints::EndpointLease;
use super::http1::{
    build_head, contains_ascii_ci, headers_request_close, parse_content_range, raw_header_str,
    raw_header_value, read_head, validate_kv_headers, HeadRead, HttpError, S3Store,
};
use super::sigv4;
use super::{GetSpec, StoreError};
use crate::xxh3::RowXxh3;

/// Hash state for one row, using the incremental fixed-length XXH3 (DP-13).
pub use crate::xxh3::RowXxh3 as RowHash;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Ident {
    pub etag: Box<str>,
    pub xxh3: [u8; 16],
    pub mac2: Option<[u8; 32]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GetFail {
    Connect,
    Reset { got: usize },
    Stalled { got: usize },
    EndpointDown,
    Truncated { got: usize },
    Status { code: u16, s3: Box<str> },
    Changed,
    Verify(&'static str),
    Protocol(&'static str),
}

impl GetFail {
    /// Connect failures and endpoint ejection switch endpoint without spending
    /// a retry (DP-05).
    pub fn endpoint_fault(&self) -> bool {
        matches!(self, GetFail::Connect | GetFail::EndpointDown)
    }

    pub fn retryable(&self) -> bool {
        match self {
            GetFail::Connect
            | GetFail::Reset { .. }
            | GetFail::Stalled { .. }
            | GetFail::EndpointDown
            | GetFail::Truncated { .. }
            | GetFail::Changed => true,
            GetFail::Status { code, .. } => {
                matches!(*code, 408 | 429 | 500 | 502 | 503 | 504)
            }
            GetFail::Verify(_) | GetFail::Protocol(_) => false,
        }
    }

    /// Metric label for `get_retries_total{reason}`.
    pub fn reason(&self) -> &'static str {
        match self {
            GetFail::Connect => "connect",
            GetFail::Reset { .. } => "reset",
            GetFail::Stalled { .. } => "stalled",
            GetFail::EndpointDown => "ep_down",
            GetFail::Truncated { .. } => "truncated",
            GetFail::Changed => "changed",
            GetFail::Status { code: 408, .. } => "status_408",
            GetFail::Status { code: 429, .. } => "status_429",
            GetFail::Status {
                code: 500 | 502 | 503 | 504,
                ..
            } => "status_5xx",
            GetFail::Status { .. } => "status",
            GetFail::Verify(_) => "verify",
            GetFail::Protocol(_) => "protocol",
        }
    }

    /// Whether the row should mark the key absent/corrupt or cooldown.
    pub fn is_verify(&self) -> bool {
        matches!(self, GetFail::Verify(_))
    }
}

#[derive(Debug, Clone, Default)]
pub struct RespMeta {
    pub status: u16,
    pub s3_code: Box<str>,
    pub request_id: Box<str>,
}

#[derive(Debug)]
pub struct GetErr {
    pub kind: GetFail,
    pub meta: RespMeta,
}

impl GetErr {
    pub fn new(kind: GetFail) -> Self {
        Self {
            kind,
            meta: RespMeta::default(),
        }
    }
    pub fn endpoint_fault(&self) -> bool {
        self.kind.endpoint_fault()
    }
    pub fn retryable(&self) -> bool {
        self.kind.retryable()
    }
    pub fn reason(&self) -> &'static str {
        self.kind.reason()
    }
}

/// Cross-attempt receive state: bytes already in `dst`, incremental hash and
/// the first response identity that subsequent responses must match.
pub struct RowSink<'a> {
    pub(crate) dst: &'a mut [u8],
    pub(crate) filled: usize,
    pub(crate) expected_len: usize,
    hash: Option<RowXxh3>,
    pub(crate) ident: Option<Ident>,
    hdr_xxh3: Option<[u8; 16]>,
    on_bytes: Option<Box<dyn Fn(usize) + Send + Sync>>,
    on_issue: Option<Box<dyn Fn() + Send + Sync>>,
    /// Bytes that will be fetched a second time because a 200 response ignored
    /// Range and restarted the row from offset 0 (DP-05 retry accounting).
    duplicate_bytes: usize,
    /// Receive-loop wakeup count and SO_RCVLOWAT leak refusals (DP-12).
    rx_wakeups: u64,
    lowat_leaks: u64,
}

impl<'a> RowSink<'a> {
    pub fn new(dst: &'a mut [u8], expected_len: usize) -> Self {
        Self {
            dst,
            filled: 0,
            expected_len,
            hash: Some(RowXxh3::new(expected_len)),
            ident: None,
            hdr_xxh3: None,
            on_bytes: None,
            on_issue: None,
            duplicate_bytes: 0,
            rx_wakeups: 0,
            lowat_leaks: 0,
        }
    }

    /// Bytes re-downloaded from offset 0 by a 200-ignore-Range response.
    pub fn take_duplicate_bytes(&mut self) -> usize {
        std::mem::take(&mut self.duplicate_bytes)
    }

    /// Install a whole-row progress callback (engine updates job rx/first-byte
    /// timestamps without changing the receive loop).
    pub fn set_on_bytes(&mut self, f: Box<dyn Fn(usize) + Send + Sync>) {
        self.on_bytes = Some(f);
    }

    /// Install a callback fired when the GET request bytes are actually
    /// written to the socket (DP-04 §5 first-get accounting).
    pub fn set_on_issue(&mut self, f: Box<dyn Fn() + Send + Sync>) {
        self.on_issue = Some(f);
    }

    pub fn take_rx_wakeups(&mut self) -> u64 {
        std::mem::take(&mut self.rx_wakeups)
    }

    pub fn take_lowat_leaks(&mut self) -> u64 {
        std::mem::take(&mut self.lowat_leaks)
    }

    pub fn note_lowat_leak(&mut self) {
        self.lowat_leaks += 1;
    }

    pub fn filled(&self) -> usize {
        self.filled
    }

    pub fn ident(&self) -> Option<&Ident> {
        self.ident.as_ref()
    }

    pub fn expected_len(&self) -> usize {
        self.expected_len
    }

    /// Drop partial bytes and start over (200 fallback, bucket switch).
    pub fn reset(&mut self, expected_len: usize) {
        self.filled = 0;
        self.expected_len = expected_len;
        self.hash = Some(RowXxh3::new(expected_len));
        self.ident = None;
        self.hdr_xxh3 = None;
    }

    pub fn advance(&mut self, n: usize) -> Result<(), GetFail> {
        if n == 0 {
            return Ok(());
        }
        if self.filled + n > self.dst.len() || self.filled + n > self.expected_len {
            return Err(GetFail::Protocol("body length"));
        }
        self.filled += n;
        if let Some(h) = self.hash.as_mut() {
            h.advance(self.dst, self.filled);
        }
        if let Some(f) = &self.on_bytes {
            f(n);
        }
        Ok(())
    }

    /// Verify the whole-row digest against the response header.
    pub fn finish(&mut self) -> Result<(), GetFail> {
        if self.filled != self.expected_len {
            return Err(GetFail::Truncated { got: self.filled });
        }
        let Some(h) = self.hash.take() else {
            return Err(GetFail::Protocol("hash consumed"));
        };
        let digest = h.finish(&self.dst[..self.expected_len]);
        let mut hex = [0u8; 16];
        let s = format!("{:016x}", digest);
        hex.copy_from_slice(s.as_bytes());
        let expect = self
            .hdr_xxh3
            .or_else(|| self.ident.as_ref().map(|i| i.xxh3))
            .ok_or(GetFail::Protocol("missing xxh3"))?;
        if hex.eq_ignore_ascii_case(&expect) {
            Ok(())
        } else {
            Err(GetFail::Verify("xxh3"))
        }
    }
}

/// SO_RCVLOWAT reset failure (DP-12 pool refusal).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LowatError;

/// Socket option hook (SO_RCVLOWAT, DP-12).
pub trait SocketHint {
    fn set_rcv_lowat(&self, _n: usize) -> Result<(), LowatError> {
        Ok(())
    }
    /// Actual kernel SO_RCVLOWAT (1 when the default is in effect).
    fn rcv_lowat(&self) -> usize {
        1
    }
}

impl SocketHint for TcpStream {
    fn set_rcv_lowat(&self, n: usize) -> Result<(), LowatError> {
        use std::os::unix::io::AsRawFd;
        let v: libc::c_int = n.max(1) as libc::c_int;
        // SAFETY: fd is valid for the lifetime of &self and v is a valid
        // c_int pointer for the duration of the call.
        let rc = unsafe {
            libc::setsockopt(
                self.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVLOWAT,
                &v as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(LowatError)
        }
    }

    fn rcv_lowat(&self) -> usize {
        use std::os::unix::io::AsRawFd;
        let mut v: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: valid fd and output pointer for the call duration.
        let rc = unsafe {
            libc::getsockopt(
                self.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVLOWAT,
                &mut v as *mut _ as *mut libc::c_void,
                &mut len,
            )
        };
        if rc == 0 && v >= 1 {
            v as usize
        } else {
            usize::MAX
        }
    }
}

pub const CHUNK: usize = 256 << 10;
pub const LOWAT: usize = 512 << 10;
pub const TICK_MS: u64 = 100;
pub const PROBE_AFTER_MS: u64 = 100;
pub const BODY_STALL_MS: u64 = 800;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Phase {
    Connect,
    #[allow(dead_code)]
    Header,
    Body,
}

/// One attempt's progress watchdog (single timer; progress only bumps a
/// timestamp, DP-12).
pub struct Watch<'a> {
    start_ms: u64,
    last_progress_ms: u64,
    sent_ms: u64,
    first_byte_cap_ms: u64,
    body_stall_ms: u64,
    phase: Phase,
    lease: Option<&'a EndpointLease>,
    is_get: bool,
    got: usize,
}

impl<'a> Watch<'a> {
    pub fn new(
        start_ms: u64,
        first_byte_cap_ms: u64,
        body_stall_ms: u64,
        lease: Option<&'a EndpointLease>,
        is_get: bool,
    ) -> Self {
        Self {
            start_ms,
            last_progress_ms: start_ms,
            sent_ms: start_ms,
            first_byte_cap_ms,
            body_stall_ms,
            phase: Phase::Connect,
            lease,
            is_get,
            got: 0,
        }
    }

    pub(crate) fn set_phase(&mut self, p: Phase) {
        self.phase = p;
    }

    pub fn progress(&mut self, n: usize) {
        self.last_progress_ms = now_ms();
        self.got += n;
    }

    pub fn on_tick(&mut self, now: u64) -> Option<GetFail> {
        if let Some(l) = self.lease {
            if l.gone() {
                return Some(GetFail::EndpointDown);
            }
        }
        let idle = now.saturating_sub(self.last_progress_ms);
        if idle >= PROBE_AFTER_MS {
            if let Some(l) = self.lease {
                l.set().on_idle(l.index(), self.start_ms, now, false);
            }
        }
        match self.phase {
            Phase::Connect => None,
            Phase::Header if now.saturating_sub(self.sent_ms) >= self.first_byte_cap_ms => {
                if self.is_get {
                    if let Some(l) = self.lease {
                        l.set().on_no_first_byte(l.index(), self.sent_ms, now);
                    }
                }
                Some(GetFail::Stalled { got: 0 })
            }
            Phase::Body if idle >= self.body_stall_ms => Some(GetFail::Stalled { got: self.got }),
            _ => None,
        }
    }

    async fn tick(&mut self) -> Option<GetFail> {
        tokio::time::sleep(Duration::from_millis(TICK_MS)).await;
        self.on_tick(now_ms())
    }
}

/// Stream a body into `sink` in 256 KiB chunks, optionally using
/// SO_RCVLOWAT=min(512 KiB, remaining). The low-water mark is always reset to 1
/// before returning, including on error.
pub async fn recv_body<S: AsyncRead + Unpin + SocketHint>(
    s: &mut S,
    sink: &mut RowSink<'_>,
    end: usize,
    w: &mut Watch<'_>,
    lowat: bool,
) -> Result<(), GetFail> {
    let mut cur = 1usize;
    let mut starved = false;
    let mut result: Result<(), GetFail> = Ok(());
    while sink.filled < end {
        sink.rx_wakeups = sink.rx_wakeups.saturating_add(1);
        let left = end - sink.filled;
        let want = if lowat && !starved {
            LOWAT.min(left).max(1)
        } else {
            1
        };
        if want != cur && s.set_rcv_lowat(want).is_ok() {
            cur = want;
        }
        let upto = sink.filled + CHUNK.min(left);
        let read_res = {
            let dst_slice = &mut sink.dst[sink.filled..upto];
            tokio::select! {
                biased;
                r = s.read(dst_slice) => Some(r),
                r = w.tick() => {
                    if let Some(e) = r {
                        result = Err(e);
                        break;
                    }
                    starved = true;
                    None
                }
            }
        };
        let Some(r) = read_res else { continue };
        match r {
            Ok(0) => {
                result = Err(GetFail::Truncated { got: sink.filled });
                break;
            }
            Ok(n) => {
                if let Err(e) = sink.advance(n) {
                    result = Err(e);
                    break;
                }
                w.progress(n);
                starved = false;
            }
            Err(_) => {
                result = Err(GetFail::Reset { got: sink.filled });
                break;
            }
        }
    }
    if cur != 1 && s.set_rcv_lowat(1).is_ok() {
        cur = 1;
    }
    if cur != 1 || s.rcv_lowat() != 1 {
        sink.note_lowat_leak();
    }
    result
}

pub struct GetRowRequest<'a> {
    pub bucket: &'a str,
    pub object_key: &'a str,
    pub spec: &'a GetSpec<'a>,
}

#[derive(Clone, Copy, Debug)]
pub struct RowGetOpts {
    pub first_byte_cap_ms: u64,
    pub body_stall_ms: u64,
    pub lowat: bool,
}

impl Default for RowGetOpts {
    fn default() -> Self {
        Self {
            first_byte_cap_ms: 5000,
            body_stall_ms: BODY_STALL_MS,
            lowat: true,
        }
    }
}

fn parse_s3_code(body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    if let Some(start) = text.find("<Code>") {
        let rest = &text[start + 6..];
        if let Some(end) = rest.find("</Code>") {
            return rest[..end].trim().to_string();
        }
    }
    String::new()
}

fn map_http_err(e: HttpError, got: usize) -> GetFail {
    match e {
        HttpError::Timeout(_) => GetFail::Stalled { got },
        HttpError::Connect(_) => GetFail::Connect,
        HttpError::ShortBody { .. } => GetFail::Truncated { got },
        HttpError::Io(_) => {
            if got == 0 {
                GetFail::Connect
            } else {
                GetFail::Reset { got }
            }
        }
        HttpError::VerifyHeader(r) => GetFail::Verify(match r.as_str() {
            "ns" => "ns",
            "key" => "key",
            "parent" => "parent",
            "xxh3" => "xxh3",
            "mac" => "mac",
            _ => "header",
        }),
        HttpError::LengthMismatch { .. } => GetFail::Protocol("length"),
        HttpError::Parse(_) => GetFail::Protocol("parse"),
        HttpError::MissingContentLength | HttpError::Chunked => GetFail::Protocol("length"),
        _ => GetFail::Protocol("http"),
    }
}

struct ErrHead {
    status: u16,
    content_length: Option<usize>,
    close: bool,
    declining: bool,
    request_id: String,
}

impl S3Store {
    /// One GET attempt (or resumable continuation) into `sink` against a
    /// specific endpoint lease. The caller drives endpoint switching and retry
    /// budgets (DP-05).
    pub async fn get_row(
        &self,
        req: &GetRowRequest<'_>,
        sink: &mut RowSink<'_>,
        lease: &EndpointLease,
        opts: &RowGetOpts,
    ) -> Result<(), GetErr> {
        let idx = lease.index();
        let authority = lease.authority().to_string();
        let raw_path = format!("/{}/{}", req.bucket, req.object_key);
        let encoded = sigv4::canonical_uri(&raw_path);
        let first_cap = Duration::from_millis(opts.first_byte_cap_ms.max(1));

        for attempt in 0..2 {
            let force_fresh = attempt > 0;
            let (mut stream, from_pool) = match self.client.acquire(&authority, force_fresh).await {
                Ok(v) => v,
                Err(e) => {
                    let refused = e.to_string().to_ascii_lowercase().contains("refused");
                    lease.set().on_connect_fail(idx, now_ms(), refused);
                    return Err(GetErr::new(GetFail::Connect));
                }
            };

            let ranged = sink.filled > 0;
            let mut extra = BTreeMap::new();
            if ranged {
                let end = sink.expected_len.saturating_sub(1);
                extra.insert(
                    "range".to_string(),
                    format!("bytes={}-{}", sink.filled, end),
                );
                if let Some(id) = sink.ident.as_ref() {
                    extra.insert("if-match".to_string(), id.etag.to_string());
                }
            }
            let headers = self.signed_headers("GET", &raw_path, "", &authority, extra);
            let head = build_head("GET", &encoded, "", &authority, &headers, None);
            let start_ms = now_ms();
            if let Err(e) = self.client.write_request(&mut stream, &head, None).await {
                // Transparent fresh-connection resend before any response byte
                // arrived, even for a resumed (filled > 0) GET (DP-05 §6).
                if from_pool && attempt == 0 {
                    continue;
                }
                let refused = e.to_string().to_ascii_lowercase().contains("refused");
                lease.set().on_connect_fail(idx, start_ms, refused);
                return Err(GetErr::new(map_http_err(e, sink.filled)));
            }
            // The GET request bytes are now on the socket: record first_get
            // at the real send point (DP-04 §5, C008).
            if let Some(f) = sink.on_issue.as_ref() {
                f();
            }

            // Header wait driven by the 100 ms watchdog: Phase::Header emits
            // on_idle probes for blackholed headers and signals the first-byte
            // cap once instead of a single non-ticking timeout.
            let head_read = {
                let head_fut = read_head(&mut stream, first_cap);
                tokio::pin!(head_fut);
                let mut hwatch = Watch::new(
                    start_ms,
                    opts.first_byte_cap_ms,
                    opts.body_stall_ms,
                    Some(lease),
                    true,
                );
                hwatch.set_phase(Phase::Header);
                let wait_res: Result<Result<HeadRead, HttpError>, GetFail> = loop {
                    tokio::select! {
                        r = &mut head_fut => break Ok(r),
                        t = hwatch.tick() => {
                            if let Some(e) = t {
                                break Err(e);
                            }
                        }
                    }
                };
                match wait_res {
                    Ok(Ok(h)) => h,
                    Ok(Err(HttpError::Timeout(_))) => {
                        lease.set().on_no_first_byte(idx, start_ms, now_ms());
                        return Err(GetErr::new(GetFail::Stalled { got: sink.filled }));
                    }
                    Ok(Err(e)) => {
                        if from_pool && attempt == 0 {
                            continue;
                        }
                        let refused = e.to_string().to_ascii_lowercase().contains("refused");
                        lease.set().on_connect_fail(idx, now_ms(), refused);
                        return Err(GetErr::new(map_http_err(e, sink.filled)));
                    }
                    Err(e) => {
                        return Err(GetErr::new(e));
                    }
                }
            };

            // Parse the head into owned values before streaming the body.
            enum Parsed {
                Ok {
                    status: u16,
                    close: bool,
                    content_length: usize,
                    header_xxh3: [u8; 16],
                    etag: String,
                    request_id: String,
                    range: Option<(u64, u64, Option<u64>)>,
                },
                Err(ErrHead),
            }
            let parsed = {
                let mut header_storage = [httparse::EMPTY_HEADER; 128];
                let mut resp = httparse::Response::new(&mut header_storage);
                let status = match resp.parse(&head_read.buf[..head_read.header_len]) {
                    Ok(httparse::Status::Complete(_)) => resp.code.unwrap_or(0),
                    _ => {
                        return Err(GetErr::new(GetFail::Protocol("response head")));
                    }
                };
                let raw = resp.headers;
                if let Some(te) = raw_header_value(raw, "transfer-encoding") {
                    if contains_ascii_ci(te, b"chunked") {
                        return Err(GetErr::new(GetFail::Protocol("chunked")));
                    }
                }
                let close = headers_request_close(raw);
                let request_id = raw_header_str(raw, "x-amz-request-id")
                    .unwrap_or("")
                    .to_string();
                if status != 200 && status != 206 {
                    let content_length =
                        raw_header_str(raw, "content-length").and_then(|v| v.parse::<usize>().ok());
                    Parsed::Err(ErrHead {
                        status,
                        content_length,
                        close,
                        declining: false,
                        request_id,
                    })
                } else {
                    let header_xxh3 = match validate_kv_headers(raw, req.spec) {
                        Ok(h) => h,
                        Err(HttpError::VerifyHeader(r)) => {
                            drop(stream);
                            return Err(GetErr {
                                kind: GetFail::Verify(match r.as_str() {
                                    "ns" => "ns",
                                    "key" => "key",
                                    "parent" => "parent",
                                    "xxh3" => "xxh3",
                                    "mac" => "mac",
                                    _ => "header",
                                }),
                                meta: RespMeta {
                                    status,
                                    s3_code: "".into(),
                                    request_id: request_id.into(),
                                },
                            });
                        }
                        Err(_) => {
                            return Err(GetErr::new(GetFail::Protocol("headers")));
                        }
                    };
                    let Some(cl) =
                        raw_header_str(raw, "content-length").and_then(|v| v.parse::<usize>().ok())
                    else {
                        return Err(GetErr::new(GetFail::Protocol("content-length")));
                    };
                    let etag = raw_header_str(raw, "etag").unwrap_or("").to_string();
                    if etag.is_empty() {
                        return Err(GetErr::new(GetFail::Protocol("etag")));
                    }
                    let range = raw_header_str(raw, "content-range").and_then(parse_content_range);
                    Parsed::Ok {
                        status,
                        close,
                        content_length: cl,
                        header_xxh3,
                        etag,
                        request_id,
                        range,
                    }
                }
            };

            let (status, close, content_length, header_xxh3, etag, request_id, range) = match parsed
            {
                Parsed::Ok {
                    status,
                    close,
                    content_length,
                    header_xxh3,
                    etag,
                    request_id,
                    range,
                } => (
                    status,
                    close,
                    content_length,
                    header_xxh3,
                    etag,
                    request_id,
                    range,
                ),
                Parsed::Err(eh) => {
                    // Drain a small error body so the connection can be pooled.
                    let mut body = Vec::new();
                    let prefix = &head_read.buf[head_read.body_start..];
                    let take = prefix.len().min(64 * 1024);
                    body.extend_from_slice(&prefix[..take]);
                    if let Some(cl) = eh.content_length {
                        let want = cl.min(64 * 1024);
                        let mut remaining = want.saturating_sub(body.len());
                        let mut tmp = [0u8; 4096];
                        while remaining > 0 {
                            let lim = remaining.min(tmp.len());
                            match tokio::time::timeout(
                                Duration::from_millis(200),
                                stream.read(&mut tmp[..lim]),
                            )
                            .await
                            {
                                Ok(Ok(0)) | Err(_) | Ok(Err(_)) => break,
                                Ok(Ok(n)) => {
                                    body.extend_from_slice(&tmp[..n]);
                                    remaining -= n;
                                }
                            }
                        }
                    }
                    let s3 = parse_s3_code(&body);
                    let now = now_ms();
                    lease.set().on_status(idx, eh.status, now);
                    let lowat = stream.rcv_lowat();
                    if eh.close || body.len() >= 64 * 1024 || lowat != 1 {
                        if lowat != 1 {
                            sink.note_lowat_leak();
                        }
                        drop(stream);
                    } else {
                        self.client
                            .return_pooled_lowat(&authority, stream, lowat)
                            .await;
                    }
                    let kind = if eh.status == 412 {
                        GetFail::Changed
                    } else {
                        GetFail::Status {
                            code: eh.status,
                            s3: s3.clone().into(),
                        }
                    };
                    let _ = eh.declining;
                    return Err(GetErr {
                        kind,
                        meta: RespMeta {
                            status: eh.status,
                            s3_code: s3.into(),
                            request_id: eh.request_id.into(),
                        },
                    });
                }
            };

            // Validate identity / range before touching sink bytes.
            let ident = Ident {
                etag: etag.clone().into(),
                xxh3: header_xxh3,
                mac2: None,
            };
            if status == 206 {
                if !ranged {
                    return Err(GetErr::new(GetFail::Protocol("unexpected 206")));
                }
                let remaining = sink.expected_len - sink.filled;
                if content_length != remaining {
                    return Err(GetErr::new(GetFail::Protocol("206 length")));
                }
                let Some((a, b, total)) = range else {
                    return Err(GetErr::new(GetFail::Protocol("content-range")));
                };
                if a != sink.filled as u64
                    || b + 1 != sink.expected_len as u64
                    || total != Some(sink.expected_len as u64)
                {
                    return Err(GetErr::new(GetFail::Protocol("content-range")));
                }
                if let Some(prev) = sink.ident.as_ref() {
                    if prev != &ident {
                        return Err(GetErr::new(GetFail::Changed));
                    }
                } else {
                    sink.ident = Some(ident.clone());
                    sink.hdr_xxh3 = Some(header_xxh3);
                }
            } else {
                // 200: server ignored Range (or first attempt). Start from 0.
                if content_length != sink.expected_len {
                    return Err(GetErr::new(GetFail::Protocol("length")));
                }
                // Compare identity before resetting: reset() clears ident, so
                // checking afterwards would make Changed detection dead.
                if let Some(prev) = sink.ident.as_ref() {
                    if prev != &ident {
                        return Err(GetErr::new(GetFail::Changed));
                    }
                }
                if sink.filled > 0 {
                    // 200 ignored our Range: the prefix already received will
                    // be fetched a second time, so charge it as duplicate.
                    sink.duplicate_bytes = sink.duplicate_bytes.saturating_add(sink.filled);
                }
                if sink.filled > 0 || sink.ident.is_some() {
                    sink.reset(sink.expected_len);
                }
                sink.ident = Some(ident.clone());
                sink.hdr_xxh3 = Some(header_xxh3);
            }

            let body_len = content_length;
            let prefix = &head_read.buf[head_read.body_start..];
            if prefix.len() > body_len {
                return Err(GetErr::new(GetFail::Protocol("body prefix")));
            }
            if !prefix.is_empty() {
                let s = sink.filled;
                let n = prefix.len();
                if s + n > sink.dst.len() {
                    return Err(GetErr::new(GetFail::Protocol("slot length")));
                }
                sink.dst[s..s + n].copy_from_slice(prefix);
                if let Err(e) = sink.advance(n) {
                    return Err(GetErr::new(e));
                }
            }
            let end = sink.expected_len;
            let mut watch = Watch::new(
                start_ms,
                opts.first_byte_cap_ms,
                opts.body_stall_ms,
                Some(lease),
                true,
            );
            watch.set_phase(Phase::Body);
            let leaks_before = sink.lowat_leaks;
            let r = recv_body(&mut stream, sink, end, &mut watch, opts.lowat).await;
            if let Err(e) = r {
                let now = now_ms();
                if matches!(e, GetFail::Reset { .. }) {
                    lease.set().on_idle(idx, start_ms, now, true);
                }
                if stream.rcv_lowat() != 1 && sink.lowat_leaks == leaks_before {
                    sink.note_lowat_leak();
                }
                drop(stream);
                return Err(GetErr {
                    kind: e,
                    meta: RespMeta {
                        status,
                        s3_code: "".into(),
                        request_id: request_id.into(),
                    },
                });
            }
            if let Err(e) = sink.finish() {
                drop(stream);
                return Err(GetErr {
                    kind: e,
                    meta: RespMeta {
                        status,
                        s3_code: "".into(),
                        request_id: request_id.into(),
                    },
                });
            }
            let lowat = stream.rcv_lowat();
            if !close && lowat == 1 {
                self.client
                    .return_pooled_lowat(&authority, stream, lowat)
                    .await;
            } else {
                if lowat != 1 && sink.lowat_leaks == leaks_before {
                    sink.note_lowat_leak();
                }
                drop(stream);
            }
            lease.set().on_success(idx, now_ms());
            return Ok(());
        }
        Err(GetErr::new(GetFail::Connect))
    }
}

fn now_ms() -> u64 {
    crate::clock::now_ms()
}

/// Convert a StoreError from the legacy path for callers sharing classification.
pub fn classify_store_error(e: &StoreError, got: usize) -> GetFail {
    match e {
        StoreError::Timeout(_) => GetFail::Stalled { got },
        StoreError::ShortBody { .. } => GetFail::Truncated { got },
        StoreError::LengthMismatch { .. } => GetFail::Protocol("length"),
        StoreError::VerifyHeader(_) => GetFail::Verify("header"),
        StoreError::Chunked | StoreError::MissingContentLength => GetFail::Protocol("length"),
        StoreError::Status { status, code } => GetFail::Status {
            code: *status,
            s3: code.clone().into(),
        },
        StoreError::Http(_) => GetFail::Connect,
        _ => GetFail::Protocol("store"),
    }
}
