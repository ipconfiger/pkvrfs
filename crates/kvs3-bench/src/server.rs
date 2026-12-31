use crate::bodies::{parse_kv_object_key, BodyStore};
use crate::hostcpu;
use crate::rules::{self, Action, RulesDoc, RulesState};
use serde_json::json;
use std::collections::BTreeMap;
use std::io;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt, Interest};
use tokio::net::{TcpListener, TcpStream};

#[derive(Clone)]
pub struct MemObj {
    pub body: Vec<u8>,
    pub etag: String,
    pub meta: BTreeMap<String, String>,
    pub last_modified: String,
}

#[derive(Default)]
pub struct Stats {
    pub requests: AtomicU64,
    pub get_kv: AtomicU64,
    pub get_mem: AtomicU64,
    pub put: AtomicU64,
    pub delete: AtomicU64,
    pub list: AtomicU64,
    pub bytes_sent: AtomicU64,
    pub bytes_recv: AtomicU64,
    pub bytes_discarded: AtomicU64,
    pub errors: AtomicU64,
    pub injected: AtomicU64,
    pub blackholed: AtomicU64,
    pub connections: AtomicU64,
    pub active_connections: AtomicU64,
}

impl Stats {
    pub fn reset(&self) {
        for a in [
            &self.requests,
            &self.get_kv,
            &self.get_mem,
            &self.put,
            &self.delete,
            &self.list,
            &self.bytes_sent,
            &self.bytes_recv,
            &self.bytes_discarded,
            &self.errors,
            &self.injected,
            &self.blackholed,
        ] {
            a.store(0, Ordering::Relaxed);
        }
    }

    fn inc(a: &AtomicU64, n: u64) {
        a.fetch_add(n, Ordering::Relaxed);
    }

    pub fn to_json(&self, shared: &Shared) -> serde_json::Value {
        let pid = std::process::id();
        let snap = hostcpu::snapshot(Some(pid)).ok();
        let (cpu_s, max_thread_cpu_s, threads) = match &snap {
            Some(s) => {
                let max = s.threads.iter().map(|t| t.cpu_s).fold(0.0f64, f64::max);
                (s.proc_cpu_s.unwrap_or(0.0), max, s.threads.clone())
            }
            None => (0.0, 0.0, Vec::new()),
        };
        json!({
            "pid": pid,
            "row_bytes": shared.row_bytes,
            "workers": shared.workers,
            "uptime_s": shared.start.elapsed().as_secs_f64(),
            "connections": self.connections.load(Ordering::Relaxed),
            "active_connections": self.active_connections.load(Ordering::Relaxed),
            "requests": self.requests.load(Ordering::Relaxed),
            "get_kv": self.get_kv.load(Ordering::Relaxed),
            "get_mem": self.get_mem.load(Ordering::Relaxed),
            "put": self.put.load(Ordering::Relaxed),
            "delete": self.delete.load(Ordering::Relaxed),
            "list": self.list.load(Ordering::Relaxed),
            "bytes_sent": self.bytes_sent.load(Ordering::Relaxed),
            "bytes_recv": self.bytes_recv.load(Ordering::Relaxed),
            "bytes_discarded": self.bytes_discarded.load(Ordering::Relaxed),
            "errors": self.errors.load(Ordering::Relaxed),
            "injected": self.injected.load(Ordering::Relaxed),
            "blackholed": self.blackholed.load(Ordering::Relaxed),
            "cpu_s": cpu_s,
            "max_thread_cpu_s": max_thread_cpu_s,
            "threads": threads,
        })
    }
}

pub struct Shared {
    pub bodies: BodyStore,
    pub row_bytes: usize,
    pub workers: usize,
    pub memory: Mutex<BTreeMap<String, MemObj>>,
    pub parents: Mutex<BTreeMap<String, String>>,
    pub rules: RulesState,
    pub stats: Stats,
    pub start: Instant,
}

impl Shared {
    pub fn new(bodies: BodyStore, workers: usize) -> Self {
        let row_bytes = bodies.row_bytes();
        Self {
            bodies,
            row_bytes,
            workers,
            memory: Mutex::new(BTreeMap::new()),
            parents: Mutex::new(BTreeMap::new()),
            rules: RulesState::new(),
            stats: Stats::default(),
            start: Instant::now(),
        }
    }

    pub fn select_action_detailed(&self, method: &str, key: &str) -> (Option<Action>, bool) {
        let hash = rules::hash_key_for(key);
        match self.rules.select_detailed(method, key, &hash) {
            Some((action, apply_then_error)) => {
                self.stats.injected.fetch_add(1, Ordering::Relaxed);
                (Some(action), apply_then_error)
            }
            None => (None, false),
        }
    }

    pub fn select_action(&self, method: &str, key: &str) -> Option<Action> {
        self.select_action_detailed(method, key).0
    }
}

#[derive(Debug)]
struct RequestHead {
    method: String,
    target: String,
    headers: BTreeMap<String, String>,
    keep_alive: bool,
}

struct Conn {
    stream: TcpStream,
    buf: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
enum Decision {
    Keep,
    Close,
}

enum Payload {
    Mem(Vec<u8>),
    File { fd: RawFd, len: u64 },
}

impl Payload {
    fn len(&self) -> u64 {
        match self {
            Payload::Mem(v) => v.len() as u64,
            Payload::File { len, .. } => *len,
        }
    }
}

/// RFC 3986 percent-decoding for S3 paths and query components.
/// `+` is a literal plus (S3 encodes spaces as `%20`), not form-encoded space.
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn reason(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        200 => "OK",
        204 => "No Content",
        206 => "Partial Content",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        412 => "Precondition Failed",
        416 => "Requested Range Not Satisfiable",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Error",
    }
}

fn error_xml(status: u16, code: &str) -> Vec<u8> {
    let _ = status;
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>{}</Code><Message>{}</Message></Error>",
        xml_escape(code),
        xml_escape(code)
    )
    .into_bytes()
}

fn build_head(
    status: u16,
    headers: &[(String, String)],
    content_length: u64,
    close: bool,
) -> Vec<u8> {
    let mut s = format!("HTTP/1.1 {status} {}\r\n", reason(status));
    s.push_str(&format!("Content-Length: {content_length}\r\n"));
    for (k, v) in headers {
        s.push_str(&format!("{k}: {v}\r\n"));
    }
    if close {
        s.push_str("Connection: close\r\n");
    }
    s.push_str("\r\n");
    s.into_bytes()
}

async fn write_all_flags(stream: &TcpStream, mut data: &[u8], flags: i32) -> io::Result<()> {
    while !data.is_empty() {
        stream.writable().await?;
        let fd = std::os::fd::AsRawFd::as_raw_fd(stream);
        let res = stream.try_io(Interest::WRITABLE, || {
            // SAFETY: data points to a valid slice and fd is the socket.
            let n =
                unsafe { libc::send(fd, data.as_ptr() as *const libc::c_void, data.len(), flags) };
            if n < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(n as usize)
            }
        });
        match res {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "send returned 0")),
            Ok(n) => data = &data[n..],
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

async fn sendfile_range(stream: &TcpStream, fd: RawFd, mut off: i64, end: i64) -> io::Result<()> {
    while off < end {
        stream.writable().await?;
        let res = stream.try_io(Interest::WRITABLE, || {
            let want = ((end - off) as usize).min(1 << 20);
            let sfd = std::os::fd::AsRawFd::as_raw_fd(stream);
            // SAFETY: fd is a memfd owned by this process; off points to a stack variable.
            let n = unsafe { libc::sendfile(sfd, fd, &mut off, want) };
            if n < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(n as usize)
            }
        });
        match res {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "sendfile returned 0",
                ))
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn set_linger_zero(stream: &TcpStream) -> io::Result<()> {
    let l = libc::linger {
        l_onoff: 1,
        l_linger: 0,
    };
    let fd = std::os::fd::AsRawFd::as_raw_fd(stream);
    // SAFETY: setsockopt with a valid linger pointer.
    let rc = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_LINGER,
            &l as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::linger>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn pread_exact(fd: RawFd, buf: &mut [u8], off: i64) -> io::Result<usize> {
    let mut got = 0usize;
    while got < buf.len() {
        // SAFETY: buf is valid and fd is readable at off.
        let r = unsafe {
            libc::pread(
                fd,
                buf.as_mut_ptr().add(got) as *mut libc::c_void,
                buf.len() - got,
                off + got as i64,
            )
        };
        if r < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if r == 0 {
            break;
        }
        got += r as usize;
    }
    Ok(got)
}

fn parse_request_head(buf: &[u8]) -> io::Result<Option<(RequestHead, usize)>> {
    let mut headers = [httparse::EMPTY_HEADER; 128];
    let mut req = httparse::Request::new(&mut headers);
    match req.parse(buf) {
        Ok(httparse::Status::Complete(n)) => {
            let method = req
                .method
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing method"))?
                .to_string();
            let target = req
                .path
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing path"))?
                .to_string();
            let mut map = BTreeMap::new();
            for h in req.headers.iter() {
                let name = h.name.to_ascii_lowercase();
                let val = String::from_utf8_lossy(h.value).trim().to_string();
                map.insert(name, val);
            }
            let keep_alive = match req.version {
                Some(1) => map
                    .get("connection")
                    .map(|v| !v.to_ascii_lowercase().contains("close"))
                    .unwrap_or(true),
                _ => map
                    .get("connection")
                    .map(|v| v.to_ascii_lowercase().contains("keep-alive"))
                    .unwrap_or(false),
            };
            Ok(Some((
                RequestHead {
                    method,
                    target,
                    headers: map,
                    keep_alive,
                },
                n,
            )))
        }
        Ok(httparse::Status::Partial) => Ok(None),
        Err(e) => Err(io::Error::new(io::ErrorKind::InvalidData, e.to_string())),
    }
}

impl Conn {
    async fn read_head(&mut self) -> io::Result<Option<RequestHead>> {
        loop {
            if let Some((head, n)) = parse_request_head(&self.buf)? {
                self.buf.drain(..n);
                return Ok(Some(head));
            }
            let mut tmp = [0u8; 8192];
            let n = self.stream.read(&mut tmp).await?;
            if n == 0 {
                if self.buf.is_empty() {
                    return Ok(None);
                }
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "eof in request head",
                ));
            }
            self.buf.extend_from_slice(&tmp[..n]);
            if self.buf.len() > (1 << 20) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "request head too large",
                ));
            }
        }
    }

    async fn read_body(&mut self, n: usize) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(n.min(1 << 20));
        let take = self.buf.len().min(n);
        out.extend(self.buf.drain(..take));
        while out.len() < n {
            let want = (n - out.len()).min(1 << 20);
            let old = out.len();
            out.resize(old + want, 0);
            let got = self.stream.read(&mut out[old..]).await?;
            if got == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "eof in request body",
                ));
            }
            out.truncate(old + got);
        }
        Ok(out)
    }

    /// Discard a request body without copying it into userspace using
    /// recv(MSG_TRUNC). The kernel validates the supplied buffer length and
    /// drops the data. Returns the number of bytes discarded.
    async fn discard_body_trunc(&mut self, mut n: u64, dummy: &mut [u8]) -> io::Result<u64> {
        let mut discarded = 0u64;
        let take = (self.buf.len() as u64).min(n) as usize;
        self.buf.drain(..take);
        n -= take as u64;
        discarded += take as u64;
        while n > 0 {
            self.stream.readable().await?;
            let want = (n.min(dummy.len() as u64)).max(1) as usize;
            let fd = std::os::fd::AsRawFd::as_raw_fd(&self.stream);
            let res = self.stream.try_io(Interest::READABLE, || {
                // SAFETY: dummy is writable for want bytes; MSG_TRUNC discards data.
                let r = unsafe {
                    libc::recv(
                        fd,
                        dummy.as_mut_ptr() as *mut libc::c_void,
                        want,
                        libc::MSG_TRUNC,
                    )
                };
                if r < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(r as usize)
                }
            });
            match res {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "eof in discarded body",
                    ))
                }
                Ok(k) => {
                    let k = (k as u64).min(n);
                    n -= k;
                    discarded += k;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
        }
        Ok(discarded)
    }
}

async fn wait_for_close(conn: &mut Conn) {
    conn.buf.clear();
    let mut tmp = [0u8; 4096];
    loop {
        match conn.stream.read(&mut tmp).await {
            Ok(0) => break,
            Ok(_) => continue,
            Err(_) => break,
        }
    }
}

async fn send_part(
    conn: &mut Conn,
    payload: &Payload,
    start: u64,
    end: u64,
    flags: i32,
    stats: &Stats,
) -> io::Result<()> {
    if end <= start {
        return Ok(());
    }
    match payload {
        Payload::Mem(v) => {
            let s = start as usize;
            let e = (end as usize).min(v.len());
            if s < e {
                write_all_flags(&conn.stream, &v[s..e], flags).await?;
                Stats::inc(&stats.bytes_sent, (e - s) as u64);
            }
        }
        Payload::File { fd, len } => {
            let end = end.min(*len);
            if end > start {
                sendfile_range(&conn.stream, *fd, start as i64, end as i64).await?;
                Stats::inc(&stats.bytes_sent, end - start);
            }
        }
    }
    Ok(())
}

async fn send_corrupt(
    conn: &mut Conn,
    payload: &Payload,
    offset: u64,
    stats: &Stats,
) -> io::Result<()> {
    match payload {
        Payload::Mem(v) => {
            if offset >= v.len() as u64 {
                write_all_flags(&conn.stream, v, 0).await?;
                Stats::inc(&stats.bytes_sent, v.len() as u64);
                return Ok(());
            }
            let off = offset as usize;
            if off > 0 {
                write_all_flags(&conn.stream, &v[..off], libc::MSG_MORE).await?;
            }
            let flipped = [v[off] ^ 0xff];
            write_all_flags(
                &conn.stream,
                &flipped,
                if off + 1 < v.len() { libc::MSG_MORE } else { 0 },
            )
            .await?;
            if off + 1 < v.len() {
                write_all_flags(&conn.stream, &v[off + 1..], 0).await?;
            }
            Stats::inc(&stats.bytes_sent, v.len() as u64);
        }
        Payload::File { fd, len } => {
            let mut pos = 0u64;
            let mut buf = vec![0u8; 64 * 1024];
            while pos < *len {
                let want = ((*len - pos) as usize).min(buf.len());
                let got = pread_exact(*fd, &mut buf[..want], pos as i64)?;
                if got == 0 {
                    break;
                }
                if offset >= pos && offset < pos + got as u64 {
                    let idx = (offset - pos) as usize;
                    buf[idx] ^= 0xff;
                }
                let last = pos + got as u64 >= *len;
                write_all_flags(
                    &conn.stream,
                    &buf[..got],
                    if last { 0 } else { libc::MSG_MORE },
                )
                .await?;
                pos += got as u64;
            }
            Stats::inc(&stats.bytes_sent, *len);
        }
    }
    Ok(())
}

async fn send_rate(
    conn: &mut Conn,
    payload: &Payload,
    bytes_per_s: u64,
    stats: &Stats,
) -> io::Result<()> {
    let len = payload.len();
    if bytes_per_s == 0 {
        return send_part(conn, payload, 0, len, 0, stats).await;
    }
    let t0 = Instant::now();
    let mut pos = 0u64;
    while pos < len {
        let end = (pos + 64 * 1024).min(len);
        let last = end >= len;
        let flags = if last { 0 } else { libc::MSG_MORE };
        send_part(conn, payload, pos, end, flags, stats).await?;
        pos = end;
        let target = Duration::from_secs_f64(pos as f64 / bytes_per_s as f64);
        if let Some(remain) = target.checked_sub(t0.elapsed()) {
            tokio::time::sleep(remain).await;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn send_payload(
    conn: &mut Conn,
    shared: &Arc<Shared>,
    status: u16,
    headers: Vec<(String, String)>,
    payload: Payload,
    action: Option<Action>,
    is_head: bool,
    keep_alive: bool,
) -> io::Result<Decision> {
    if let Some(Action::Delay { .. }) = action {
        let ms = action.as_ref().map(Action::delay_ms).unwrap_or(0);
        if ms > 0 {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
    }
    if let Some(Action::Blackhole) = action {
        shared.stats.blackholed.fetch_add(1, Ordering::Relaxed);
        // Accepted connection, never respond until client closes.
        wait_for_close(conn).await;
        return Ok(Decision::Close);
    }
    if let Some(Action::Error {
        status: st,
        code,
        retry_after_s,
    }) = &action
    {
        let body = error_xml(*st, code);
        let mut initial = vec![("Content-Type".to_string(), "application/xml".to_string())];
        if let Some(sec) = retry_after_s {
            initial.push(("Retry-After".to_string(), sec.to_string()));
        }
        initial.extend(headers);
        let close = !keep_alive;
        let head = build_head(*st, &initial, body.len() as u64, close);
        write_all_flags(&conn.stream, &head, 0).await?;
        if !is_head {
            write_all_flags(&conn.stream, &body, 0).await?;
        }
        shared.stats.errors.fetch_add(1, Ordering::Relaxed);
        return Ok(if close {
            Decision::Close
        } else {
            Decision::Keep
        });
    }

    let len = payload.len();
    let effective_len = if is_head { 0 } else { len };
    let (first_len, closes) = match &action {
        Some(Action::Stall { after_bytes, .. }) => ((*after_bytes).min(effective_len), false),
        Some(Action::Truncate { after_bytes }) => ((*after_bytes).min(effective_len), true),
        Some(Action::Reset { after_bytes }) => ((*after_bytes).min(effective_len), true),
        _ => (effective_len, false),
    };
    let close = !keep_alive || closes;
    let header_flags = if first_len > 0 { libc::MSG_MORE } else { 0 };
    let head = build_head(status, &headers, len, close);
    write_all_flags(&conn.stream, &head, header_flags).await?;
    if is_head {
        if let Some(Action::Stall { ms, .. }) = action {
            if ms > 0 {
                tokio::time::sleep(Duration::from_millis(ms)).await;
            }
        }
        if let Some(Action::Reset { .. }) = action {
            let _ = set_linger_zero(&conn.stream);
        }
        return Ok(if close {
            Decision::Close
        } else {
            Decision::Keep
        });
    }

    match &action {
        Some(Action::Stall { after_bytes, ms }) => {
            let after = (*after_bytes).min(len);
            if after > 0 {
                let flags = if after < len { libc::MSG_MORE } else { 0 };
                send_part(conn, &payload, 0, after, flags, &shared.stats).await?;
            }
            if *ms > 0 {
                tokio::time::sleep(Duration::from_millis(*ms)).await;
            }
            if after < len {
                send_part(conn, &payload, after, len, 0, &shared.stats).await?;
            }
            Ok(if close {
                Decision::Close
            } else {
                Decision::Keep
            })
        }
        Some(Action::Truncate { after_bytes }) => {
            let after = (*after_bytes).min(len);
            if after > 0 {
                send_part(conn, &payload, 0, after, 0, &shared.stats).await?;
            }
            let _ = conn.stream.shutdown().await;
            Ok(Decision::Close)
        }
        Some(Action::Reset { after_bytes }) => {
            let after = (*after_bytes).min(len);
            if after > 0 {
                send_part(conn, &payload, 0, after, 0, &shared.stats).await?;
            }
            let _ = set_linger_zero(&conn.stream);
            Ok(Decision::Close)
        }
        Some(Action::Rate { .. }) => {
            let rate = action.as_ref().map(Action::rate_bytes_per_s).unwrap_or(0);
            if len > 0 {
                send_rate(conn, &payload, rate, &shared.stats).await?;
            }
            Ok(if close {
                Decision::Close
            } else {
                Decision::Keep
            })
        }
        Some(Action::Corrupt { .. }) => {
            let offset = action
                .as_ref()
                .and_then(Action::corrupt_offset)
                .unwrap_or(0);
            if len > 0 {
                send_corrupt(conn, &payload, offset, &shared.stats).await?;
            }
            Ok(if close {
                Decision::Close
            } else {
                Decision::Keep
            })
        }
        _ => {
            if len > 0 {
                send_part(conn, &payload, 0, len, 0, &shared.stats).await?;
            }
            Ok(if close {
                Decision::Close
            } else {
                Decision::Keep
            })
        }
    }
}

async fn send_simple_error(
    conn: &mut Conn,
    shared: &Arc<Shared>,
    status: u16,
    code: &str,
    keep_alive: bool,
) -> io::Result<Decision> {
    shared.stats.errors.fetch_add(1, Ordering::Relaxed);
    let body = error_xml(status, code);
    let headers = vec![("Content-Type".to_string(), "application/xml".to_string())];
    send_payload(
        conn,
        shared,
        status,
        headers,
        Payload::Mem(body),
        None,
        false,
        keep_alive,
    )
    .await
}

fn content_length(head: &RequestHead) -> io::Result<usize> {
    match head.headers.get("content-length") {
        Some(v) => v
            .trim()
            .parse::<usize>()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad content-length")),
        None => Ok(0),
    }
}

async fn maybe_100_continue(conn: &mut Conn, head: &RequestHead) -> io::Result<()> {
    if let Some(exp) = head.headers.get("expect") {
        if exp.eq_ignore_ascii_case("100-continue") {
            write_all_flags(&conn.stream, b"HTTP/1.1 100 Continue\r\n\r\n", 0).await?;
        }
    }
    Ok(())
}

async fn send_json(
    conn: &mut Conn,
    shared: &Arc<Shared>,
    status: u16,
    body: String,
    keep_alive: bool,
) -> io::Result<Decision> {
    send_payload(
        conn,
        shared,
        status,
        vec![("Content-Type".to_string(), "application/json".to_string())],
        Payload::Mem(body.into_bytes()),
        None,
        false,
        keep_alive,
    )
    .await
}

async fn send_xml(
    conn: &mut Conn,
    shared: &Arc<Shared>,
    status: u16,
    body: String,
    keep_alive: bool,
) -> io::Result<Decision> {
    send_payload(
        conn,
        shared,
        status,
        vec![("Content-Type".to_string(), "application/xml".to_string())],
        Payload::Mem(body.into_bytes()),
        None,
        false,
        keep_alive,
    )
    .await
}

async fn handle_admin(
    conn: &mut Conn,
    shared: &Arc<Shared>,
    head: RequestHead,
    admin: &str,
    query: &str,
    keep_alive: bool,
) -> io::Result<Decision> {
    let cl = content_length(&head)?;
    match (head.method.as_str(), admin) {
        ("POST", "rules") => {
            let body = conn.read_body(cl).await?;
            match serde_json::from_slice::<RulesDoc>(&body) {
                Ok(doc) => {
                    let n = doc.rules.len();
                    shared.rules.replace(doc.rules);
                    send_json(
                        conn,
                        shared,
                        200,
                        json!({"rules": n}).to_string(),
                        keep_alive,
                    )
                    .await
                }
                Err(e) => {
                    send_json(
                        conn,
                        shared,
                        400,
                        json!({"error": e.to_string()}).to_string(),
                        keep_alive,
                    )
                    .await
                }
            }
        }
        ("GET", "rules") => {
            let rules = shared.rules.rules();
            let resp = serde_json::to_string(&RulesDoc { rules }).unwrap_or_else(|_| "{}".into());
            send_json(conn, shared, 200, resp, keep_alive).await
        }
        ("DELETE", "rules") => {
            shared.rules.clear();
            send_json(conn, shared, 200, "{\"rules\":0}".to_string(), keep_alive).await
        }
        ("PUT", "parents") => {
            let body = conn.read_body(cl).await?;
            match serde_json::from_slice::<BTreeMap<String, String>>(&body) {
                Ok(map) => {
                    *shared.parents.lock().unwrap() = map;
                    send_json(conn, shared, 200, "{\"ok\":true}".to_string(), keep_alive).await
                }
                Err(e) => {
                    send_json(
                        conn,
                        shared,
                        400,
                        json!({"error": e.to_string()}).to_string(),
                        keep_alive,
                    )
                    .await
                }
            }
        }
        ("GET", "parents") => {
            let map = shared.parents.lock().unwrap().clone();
            let resp = serde_json::to_string(&map).unwrap_or_else(|_| "{}".into());
            send_json(conn, shared, 200, resp, keep_alive).await
        }
        ("GET", "bodies") => {
            let resp = json!({
                "row_bytes": shared.bodies.row_bytes(),
                "count": shared.bodies.count(),
                "xxh3": shared.bodies.xxh3_all(),
            })
            .to_string();
            send_json(conn, shared, 200, resp, keep_alive).await
        }
        ("GET", "stats") => {
            let resp = shared.stats.to_json(shared).to_string();
            send_json(conn, shared, 200, resp, keep_alive).await
        }
        ("POST", "stats/reset") => {
            shared.stats.reset();
            send_json(conn, shared, 200, "{\"ok\":true}".to_string(), keep_alive).await
        }
        ("GET", "healthz") => {
            let resp = json!({"ok": true, "query": query}).to_string();
            send_json(conn, shared, 200, resp, keep_alive).await
        }
        _ => send_simple_error(conn, shared, 404, "NoSuchKey", keep_alive).await,
    }
}

fn parse_query(query: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for part in query.split('&') {
        if part.is_empty() {
            continue;
        }
        let (k, v) = match part.split_once('=') {
            Some((k, v)) => (percent_decode(k), percent_decode(v)),
            None => (percent_decode(part), String::new()),
        };
        out.insert(k, v);
    }
    out
}

fn parse_delete_keys(xml: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(xml);
    let mut keys = Vec::new();
    let mut rest = text.as_ref();
    while let Some(start) = rest.find("<Key>") {
        rest = &rest[start + 5..];
        if let Some(end) = rest.find("</Key>") {
            keys.push(xml_unescape(&rest[..end]));
            rest = &rest[end + 6..];
        } else {
            break;
        }
    }
    keys
}

async fn handle_bucket(
    conn: &mut Conn,
    shared: &Arc<Shared>,
    head: RequestHead,
    query: &str,
    keep_alive: bool,
) -> io::Result<Decision> {
    let params = parse_query(query);
    match head.method.as_str() {
        "GET" => {
            shared.stats.list.fetch_add(1, Ordering::Relaxed);
            let prefix = params.get("prefix").cloned().unwrap_or_default();
            let max_keys = params
                .get("max-keys")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(1000);
            let offset = params
                .get("continuation-token")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            let mut contents = String::new();
            let mut next_token: Option<String> = None;
            if !prefix.starts_with("kv/") {
                let mem = shared.memory.lock().unwrap();
                let matching: Vec<(&String, &MemObj)> = mem
                    .iter()
                    .filter(|(k, _)| k.starts_with(prefix.as_str()))
                    .collect();
                let slice: Vec<(&String, &MemObj)> = matching
                    .into_iter()
                    .skip(offset)
                    .take(max_keys.saturating_add(1))
                    .collect();
                let truncated = slice.len() > max_keys;
                for (k, obj) in slice.into_iter().take(max_keys) {
                    contents.push_str(&format!(
                        "<Contents><Key>{}</Key><Size>{}</Size><ETag>{}</ETag><LastModified>{}</LastModified></Contents>",
                        xml_escape(k),
                        obj.body.len(),
                        xml_escape(&obj.etag),
                        xml_escape(&obj.last_modified),
                    ));
                }
                if truncated {
                    next_token = Some((offset + max_keys).to_string());
                }
            }
            let xml = format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListBucketResult><IsTruncated>{}</IsTruncated>{}{}</ListBucketResult>",
                next_token.is_some(),
                contents,
                next_token
                    .as_ref()
                    .map(|t| format!("<NextContinuationToken>{}</NextContinuationToken>", xml_escape(t)))
                    .unwrap_or_default()
            );
            send_xml(conn, shared, 200, xml, keep_alive).await
        }
        "POST" => {
            if params.contains_key("delete") {
                let cl = content_length(&head)?;
                let body = conn.read_body(cl).await?;
                shared
                    .stats
                    .bytes_recv
                    .fetch_add(body.len() as u64, Ordering::Relaxed);
                let keys = parse_delete_keys(&body);
                let mut deleted_xml = String::new();
                {
                    let mut mem = shared.memory.lock().unwrap();
                    for k in &keys {
                        mem.remove(k);
                        deleted_xml
                            .push_str(&format!("<Deleted><Key>{}</Key></Deleted>", xml_escape(k)));
                    }
                }
                shared
                    .stats
                    .delete
                    .fetch_add(keys.len() as u64, Ordering::Relaxed);
                let xml = format!(
                    "<?xml version=\"1.0\" encoding=\"UTF-8\"?><DeleteResult>{}</DeleteResult>",
                    deleted_xml
                );
                send_xml(conn, shared, 200, xml, keep_alive).await
            } else {
                send_simple_error(conn, shared, 400, "InvalidRequest", keep_alive).await
            }
        }
        _ => send_simple_error(conn, shared, 405, "MethodNotAllowed", keep_alive).await,
    }
}

async fn handle_memory_object(
    conn: &mut Conn,
    shared: &Arc<Shared>,
    head: RequestHead,
    key: &str,
    keep_alive: bool,
) -> io::Result<Decision> {
    let is_probe = rules::is_probe_key(key);
    let method = head.method.clone();
    match method.as_str() {
        "GET" | "HEAD" => {
            shared.stats.get_mem.fetch_add(1, Ordering::Relaxed);
            let obj = {
                let mem = shared.memory.lock().unwrap();
                mem.get(key).map(|o| {
                    (
                        o.body.clone(),
                        o.etag.clone(),
                        o.meta.clone(),
                        o.last_modified.clone(),
                    )
                })
            };
            let Some((body, etag, meta, last_modified)) = obj else {
                return send_simple_error(conn, shared, 404, "NoSuchKey", keep_alive).await;
            };
            let action = if is_probe {
                None
            } else {
                shared.select_action(&method, key)
            };
            let mut headers = vec![
                (
                    "Content-Type".to_string(),
                    "application/octet-stream".to_string(),
                ),
                ("ETag".to_string(), etag),
                ("Last-Modified".to_string(), last_modified),
            ];
            for (k, v) in meta {
                headers.push((k, v));
            }
            send_payload(
                conn,
                shared,
                200,
                headers,
                Payload::Mem(body),
                action,
                method == "HEAD",
                keep_alive,
            )
            .await
        }
        "PUT" => {
            maybe_100_continue(conn, &head).await?;
            let cl = content_length(&head)?;
            let body = conn.read_body(cl).await?;
            shared
                .stats
                .bytes_recv
                .fetch_add(body.len() as u64, Ordering::Relaxed);
            let etag = format!("\"{}\"", &blake3::hash(&body).to_hex()[..32]);
            // Select a PUT fault before mutating: Error/Reset/Blackhole must
            // not commit unless the rule explicitly sets apply_then_error.
            let (action, apply_then_error) = if is_probe {
                (None, false)
            } else {
                shared.select_action_detailed("PUT", key)
            };
            let pre_fail = matches!(
                &action,
                Some(Action::Error { .. }) | Some(Action::Reset { .. }) | Some(Action::Blackhole)
            ) && !apply_then_error;
            if pre_fail {
                return send_payload(
                    conn,
                    shared,
                    200,
                    Vec::new(),
                    Payload::Mem(Vec::new()),
                    action,
                    false,
                    keep_alive,
                )
                .await;
            }
            let if_none = head
                .headers
                .get("if-none-match")
                .map(|v| v.trim().to_string());
            let if_match = head.headers.get("if-match").map(|v| v.trim().to_string());
            let mut meta = BTreeMap::new();
            for (k, v) in &head.headers {
                if k.starts_with("x-amz-meta-") {
                    meta.insert(k.clone(), v.clone());
                }
            }
            let _now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            // One memory guard spans existence check and insert so
            // If-None-Match/If-Match writers have exactly one winner.
            let cond_err = {
                let mut mem = shared.memory.lock().unwrap();
                let err = match &if_none {
                    Some(v) if v == "*" && mem.get(key).is_some() => {
                        Some((412u16, "PreconditionFailed"))
                    }
                    _ => match &if_match {
                        Some(v) => match mem.get(key) {
                            None => Some((404u16, "NoSuchKey")),
                            Some(obj)
                                if v != "*"
                                    && v.trim_matches('"') != obj.etag.trim_matches('"') =>
                            {
                                Some((412u16, "PreconditionFailed"))
                            }
                            _ => None,
                        },
                        None => None,
                    },
                };
                if err.is_none() {
                    mem.insert(
                        key.to_string(),
                        MemObj {
                            body,
                            etag: etag.clone(),
                            meta,
                            last_modified: "2026-01-01T00:00:00.000Z".to_string(),
                        },
                    );
                }
                err
            };
            if let Some((status, code)) = cond_err {
                return send_simple_error(conn, shared, status, code, keep_alive).await;
            }
            shared.stats.put.fetch_add(1, Ordering::Relaxed);
            send_payload(
                conn,
                shared,
                200,
                vec![("ETag".to_string(), etag)],
                Payload::Mem(Vec::new()),
                action,
                false,
                keep_alive,
            )
            .await
        }
        "DELETE" => {
            shared.memory.lock().unwrap().remove(key);
            shared.stats.delete.fetch_add(1, Ordering::Relaxed);
            send_payload(
                conn,
                shared,
                204,
                Vec::new(),
                Payload::Mem(Vec::new()),
                None,
                false,
                keep_alive,
            )
            .await
        }
        _ => send_simple_error(conn, shared, 405, "MethodNotAllowed", keep_alive).await,
    }
}

async fn handle_kv_object(
    conn: &mut Conn,
    shared: &Arc<Shared>,
    head: RequestHead,
    key: &str,
    keep_alive: bool,
    dummy: &mut [u8],
) -> io::Result<Decision> {
    let method = head.method.clone();
    match method.as_str() {
        "GET" | "HEAD" => {
            let Some(info) = parse_kv_object_key(key) else {
                return send_simple_error(conn, shared, 404, "NoSuchKey", keep_alive).await;
            };
            shared.stats.get_kv.fetch_add(1, Ordering::Relaxed);
            let idx = shared.bodies.body_index_for_hash0(info.hash[0]);
            let fd = shared.bodies.fd(idx);
            let xxh3 = shared.bodies.xxh3(idx).to_string();
            let row_bytes = shared.row_bytes as u64;
            let entry = {
                let parents = shared.parents.lock().unwrap();
                parents
                    .get(key)
                    .cloned()
                    .or_else(|| parents.get(&info.kid).cloned())
                    .or_else(|| parents.get(&hex::encode(&info.hash)).cloned())
                    .unwrap_or_else(|| "-".to_string())
            };
            let parent = if entry.is_empty() {
                "-".to_string()
            } else {
                entry
            };
            let headers = vec![
                (
                    "Content-Type".to_string(),
                    "application/octet-stream".to_string(),
                ),
                ("ETag".to_string(), format!("\"{xxh3}\"")),
                ("x-amz-meta-kv-ns".to_string(), info.ns.clone()),
                ("x-amz-meta-kv-key".to_string(), info.kid.clone()),
                ("x-amz-meta-kv-parent".to_string(), parent),
                ("x-amz-meta-kv-xxh3".to_string(), xxh3),
            ];
            let action = shared.select_action(&method, key);
            send_payload(
                conn,
                shared,
                200,
                headers,
                Payload::File { fd, len: row_bytes },
                action,
                method == "HEAD",
                keep_alive,
            )
            .await
        }
        "PUT" => {
            maybe_100_continue(conn, &head).await?;
            let cl = content_length(&head)?;
            let discarded = conn.discard_body_trunc(cl as u64, dummy).await?;
            shared
                .stats
                .bytes_recv
                .fetch_add(discarded, Ordering::Relaxed);
            shared
                .stats
                .bytes_discarded
                .fetch_add(discarded, Ordering::Relaxed);
            shared.stats.put.fetch_add(1, Ordering::Relaxed);
            let action = shared.select_action("PUT", key);
            let etag = head
                .headers
                .get("x-amz-meta-kv-xxh3")
                .map(|v| format!("\"{v}\""))
                .unwrap_or_else(|| "\"bench\"".to_string());
            send_payload(
                conn,
                shared,
                200,
                vec![("ETag".to_string(), etag)],
                Payload::Mem(Vec::new()),
                action,
                false,
                keep_alive,
            )
            .await
        }
        _ => send_simple_error(conn, shared, 405, "MethodNotAllowed", keep_alive).await,
    }
}

async fn handle_s3(
    conn: &mut Conn,
    shared: &Arc<Shared>,
    head: RequestHead,
    path: &str,
    query: &str,
    keep_alive: bool,
    dummy: &mut [u8],
) -> io::Result<Decision> {
    let trimmed = path.strip_prefix('/').unwrap_or(path);
    let (bucket, key) = match trimmed.split_once('/') {
        Some((b, k)) => (b, Some(k)),
        None => (trimmed, None),
    };
    if bucket.is_empty() {
        return send_simple_error(conn, shared, 400, "InvalidRequest", keep_alive).await;
    }
    match key {
        None => handle_bucket(conn, shared, head, query, keep_alive).await,
        Some(key) => {
            if rules::is_probe_key(key) {
                handle_memory_object(conn, shared, head, key, keep_alive).await
            } else if key.starts_with("kv/") {
                handle_kv_object(conn, shared, head, key, keep_alive, dummy).await
            } else {
                handle_memory_object(conn, shared, head, key, keep_alive).await
            }
        }
    }
}

pub async fn handle_connection(stream: TcpStream, shared: Arc<Shared>) {
    let _ = stream.set_nodelay(true);
    shared.stats.connections.fetch_add(1, Ordering::Relaxed);
    shared
        .stats
        .active_connections
        .fetch_add(1, Ordering::Relaxed);
    let mut conn = Conn {
        stream,
        buf: Vec::with_capacity(8192),
    };
    let mut dummy = vec![0u8; 64 * 1024];
    loop {
        let head = match conn.read_head().await {
            Ok(Some(h)) => h,
            Ok(None) => break,
            Err(_) => break,
        };
        shared.stats.requests.fetch_add(1, Ordering::Relaxed);
        let keep_alive = head.keep_alive;
        let target = head.target.clone();
        let (raw_path, raw_query) = match target.split_once('?') {
            Some((p, q)) => (p, q),
            None => (target.as_str(), ""),
        };
        let path = percent_decode(raw_path);
        let decision = if let Some(admin) = path.strip_prefix("/_peer/") {
            handle_admin(&mut conn, &shared, head, admin, raw_query, keep_alive).await
        } else {
            handle_s3(
                &mut conn, &shared, head, &path, raw_query, keep_alive, &mut dummy,
            )
            .await
        };
        match decision {
            Ok(Decision::Keep) => continue,
            Ok(Decision::Close) | Err(_) => break,
        }
    }
    shared
        .stats
        .active_connections
        .fetch_sub(1, Ordering::Relaxed);
}

pub async fn run_accept(listener: TcpListener, shared: Arc<Shared>) -> io::Result<()> {
    loop {
        let (stream, _peer) = listener.accept().await?;
        let shared = shared.clone();
        tokio::spawn(async move {
            handle_connection(stream, shared).await;
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    async fn start_server(
        row_bytes: usize,
    ) -> (
        std::net::SocketAddr,
        Arc<Shared>,
        tokio::task::JoinHandle<()>,
    ) {
        let bodies = BodyStore::new(row_bytes, 16).unwrap();
        let shared = Arc::new(Shared::new(bodies, 1));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sh = shared.clone();
        let handle = tokio::spawn(async move {
            let _ = run_accept(listener, sh).await;
        });
        (addr, shared, handle)
    }

    async fn request(
        addr: std::net::SocketAddr,
        raw: &str,
    ) -> (u16, BTreeMap<String, String>, Vec<u8>) {
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(raw.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        loop {
            let n = s.read(&mut tmp).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                let mut lines = head.lines();
                let status = lines
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .nth(1)
                    .unwrap()
                    .parse::<u16>()
                    .unwrap();
                let mut headers = BTreeMap::new();
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                    }
                }
                let cl = headers
                    .get("content-length")
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(0);
                let body_start = pos + 4;
                while buf.len() < body_start + cl {
                    let n = s.read(&mut tmp).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let body = buf[body_start..(body_start + cl).min(buf.len())].to_vec();
                return (status, headers, body);
            }
        }
        panic!("no response");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn kv_get_response_headers_and_body_length() {
        let (addr, shared, _h) = start_server(4096).await;
        let hash = "ab".repeat(32);
        let kid = format!("{hash}-g0");
        let key = format!("kv/0123456789abcdef/ab/ab/{kid}.kv");
        let req = format!("GET /kvs3-bench/{key} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
        let (status, headers, body) = request(addr, &req).await;
        assert_eq!(status, 200);
        assert_eq!(
            headers.get("content-length").map(String::as_str),
            Some("4096")
        );
        assert_eq!(
            headers.get("x-amz-meta-kv-ns").map(String::as_str),
            Some("0123456789abcdef")
        );
        assert_eq!(
            headers.get("x-amz-meta-kv-key").map(String::as_str),
            Some(kid.as_str())
        );
        assert_eq!(
            headers.get("x-amz-meta-kv-parent").map(String::as_str),
            Some("-")
        );
        let idx = shared.bodies.body_index_for_hash0(0xab);
        assert_eq!(
            headers.get("x-amz-meta-kv-xxh3").map(String::as_str),
            Some(shared.bodies.xxh3(idx))
        );
        assert_eq!(body.len(), 4096);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn probe_and_memory_table_put_conditional_delete() {
        let (addr, _shared, _h) = start_server(1024).await;
        let probe = "kv/_kvs3_probe/0123456789abcdef";
        let put = format!(
            "PUT /b/{probe} HTTP/1.1\r\nHost: x\r\nContent-Length: 4\r\nConnection: close\r\n\r\nabcd"
        );
        let (st, _, _) = request(addr, &put).await;
        assert_eq!(st, 200);
        let rules_body = r#"{"rules":[{"id":"bh","match":{"key_prefix":"kv/","method":"GET"},"action":{"type":"blackhole"}}]}"#;
        let fixed = format!(
            "POST /_peer/rules HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            rules_body.len(),
            rules_body
        );
        let (st, _, _) = request(addr, &fixed).await;
        assert_eq!(st, 200);
        let get_probe = format!("GET /b/{probe} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
        let (st, _, body) = request(addr, &get_probe).await;
        assert_eq!(st, 200);
        assert_eq!(body, b"abcd");
        let put_cond = format!(
            "PUT /b/{probe} HTTP/1.1\r\nHost: x\r\nIf-None-Match: *\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx"
        );
        let (st, _, _) = request(addr, &put_cond).await;
        assert_eq!(st, 412);
        let meta_key = "kvcat-meta/x";
        let p1 = format!(
            "PUT /b/{meta_key} HTTP/1.1\r\nHost: x\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc"
        );
        let (st, h, _) = request(addr, &p1).await;
        assert_eq!(st, 200);
        let etag = h.get("etag").unwrap().clone();
        let p2 = format!(
            "PUT /b/{meta_key} HTTP/1.1\r\nHost: x\r\nIf-Match: \"bad\"\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx"
        );
        let (st, _, _) = request(addr, &p2).await;
        assert_eq!(st, 412);
        let p3 = format!(
            "PUT /b/{meta_key} HTTP/1.1\r\nHost: x\r\nIf-Match: {etag}\r\nContent-Length: 1\r\nConnection: close\r\n\r\ny"
        );
        let (st, _, _) = request(addr, &p3).await;
        assert_eq!(st, 200);
        let p4 = "PUT /b/missing HTTP/1.1\r\nHost: x\r\nIf-Match: \"e\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let (st, _, _) = request(addr, p4).await;
        assert_eq!(st, 404);
        let del_body = "<Delete><Object><Key>kvcat-meta/x</Key></Object></Delete>";
        let del = format!(
            "POST /b?delete= HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            del_body.len(),
            del_body
        );
        let (st, _, body) = request(addr, &del).await;
        assert_eq!(st, 200);
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("<Key>kvcat-meta/x</Key>"));
        let list = "GET /b?list-type=2&prefix=kv/ HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
        let (st, _, body) = request(addr, list).await;
        assert_eq!(st, 200);
        let text = String::from_utf8_lossy(&body);
        assert!(!text.contains("<Contents>"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rules_injection_error_stall_and_parents() {
        let (addr, shared, _h) = start_server(1024).await;
        let body = r#"{"rules":[{"id":"e","match":{"key_prefix":"kv/","method":"GET"},"times_per_key":1,"action":{"type":"error","status":503,"code":"SlowDown","retry_after_s":2}}]}"#;
        let req = format!(
            "POST /_peer/rules HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let (st, _, _) = request(addr, &req).await;
        assert_eq!(st, 200);
        let hash = "cd".repeat(32);
        let key = format!("kv/ns/cd/cd/{hash}-g0.kv");
        let get = format!("GET /b/{key} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
        let (st, h, _) = request(addr, &get).await;
        assert_eq!(st, 503);
        assert_eq!(h.get("retry-after").map(String::as_str), Some("2"));
        let (st, _, _) = request(addr, &get).await;
        assert_eq!(st, 200);
        let p = format!("{{\"{hash}-g0\":\"parent-g1\"}}");
        let reqp = format!(
            "PUT /_peer/parents HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            p.len(),
            p
        );
        let (st, _, _) = request(addr, &reqp).await;
        assert_eq!(st, 200);
        let (st, h, _) = request(addr, &get).await;
        assert_eq!(st, 200);
        assert_eq!(
            h.get("x-amz-meta-kv-parent").map(String::as_str),
            Some("parent-g1")
        );
        assert_eq!(shared.stats.injected.load(Ordering::Relaxed), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn corrupt_and_truncate_actions() {
        let (addr, _shared, _h) = start_server(1024).await;
        let hash = "ef".repeat(32);
        let key = format!("kv/ns/ef/ef/{hash}-g0.kv");
        let get = format!("GET /b/{key} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
        let (st, _h, base) = request(addr, &get).await;
        assert_eq!(st, 200);
        assert_eq!(base.len(), 1024);
        let body = r#"{"rules":[{"id":"c","match":{"key_prefix":"kv/ns/","method":"GET"},"action":{"type":"corrupt","offset":3}}]}"#;
        let req = format!(
            "POST /_peer/rules HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let (st, _, _) = request(addr, &req).await;
        assert_eq!(st, 200);
        let (st, _, corrupted) = request(addr, &get).await;
        assert_eq!(st, 200);
        assert_eq!(corrupted.len(), 1024);
        assert_eq!(corrupted[3], base[3] ^ 0xff);
        assert_eq!(&corrupted[..3], &base[..3]);
        assert_eq!(&corrupted[4..], &base[4..]);
        let body = r#"{"rules":[{"id":"t","match":{"key_prefix":"kv/ns/","method":"GET"},"action":{"type":"truncate","after_bytes":100}}]}"#;
        let req = format!(
            "POST /_peer/rules HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let (st, _, _) = request(addr, &req).await;
        assert_eq!(st, 200);
        let (st, h, truncated) = request(addr, &get).await;
        assert_eq!(st, 200);
        assert_eq!(h.get("content-length").map(String::as_str), Some("1024"));
        assert_eq!(truncated.len(), 100);
    }

    #[test]
    fn parse_query_decodes_values_and_keeps_plus_literal() {
        let p =
            parse_query("list-type=2&prefix=kv%2Fns%2F&continuation-token=a%2Bb&max-keys=10&q=a+b");
        assert_eq!(p.get("prefix").map(String::as_str), Some("kv/ns/"));
        assert_eq!(p.get("continuation-token").map(String::as_str), Some("a+b"));
        assert_eq!(p.get("max-keys").map(String::as_str), Some("10"));
        assert_eq!(p.get("q").map(String::as_str), Some("a+b"));
        assert_eq!(percent_decode("a+b%2Fc%20d"), "a+b/c d");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn encoded_list_prefix_matches_memory_objects() {
        let (addr, _shared, _h) = start_server(1024).await;
        for key in ["mem/ns/a", "mem/ns/b", "mem/other"] {
            let put = format!(
                "PUT /b/{key} HTTP/1.1\r\nHost: x\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx"
            );
            let (st, _, _) = request(addr, &put).await;
            assert_eq!(st, 200);
        }
        let list = "GET /b?list-type=2&prefix=mem%2Fns%2F HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
        let (st, _, body) = request(addr, list).await;
        assert_eq!(st, 200);
        let text = String::from_utf8_lossy(&body);
        assert!(text.contains("<Key>mem/ns/a</Key>"), "{text}");
        assert!(text.contains("<Key>mem/ns/b</Key>"), "{text}");
        assert!(!text.contains("<Key>mem/other</Key>"), "{text}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn memory_table_if_none_match_has_one_winner() {
        let (addr, shared, _h) = start_server(1024).await;
        let mut tasks = Vec::new();
        for _ in 0..64 {
            tasks.push(tokio::spawn(async move {
                let req = "PUT /b/concurrent-key HTTP/1.1\r\nHost: x\r\nIf-None-Match: *\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx";
                request(addr, req).await.0
            }));
        }
        let mut ok = 0;
        let mut precondition = 0;
        for t in tasks {
            match t.await.unwrap() {
                200 => ok += 1,
                412 => precondition += 1,
                other => panic!("unexpected status {other}"),
            }
        }
        assert_eq!(ok, 1);
        assert_eq!(precondition, 63);
        assert_eq!(shared.memory.lock().unwrap().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn put_faults_skip_commit_unless_apply_then_error() {
        let (addr, _shared, _h) = start_server(1024).await;
        let rules = r#"{"rules":[{"id":"pe","match":{"key_prefix":"mem/err/","method":"PUT"},"action":{"type":"error","status":503,"code":"SlowDown"}}]}"#;
        let post = format!(
            "POST /_peer/rules HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            rules.len(),
            rules
        );
        assert_eq!(request(addr, &post).await.0, 200);
        let put = "PUT /b/mem/err/x HTTP/1.1\r\nHost: x\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx";
        assert_eq!(request(addr, put).await.0, 503);
        let clear = "DELETE /_peer/rules HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        assert_eq!(request(addr, clear).await.0, 200);
        let get = "GET /b/mem/err/x HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
        assert_eq!(request(addr, get).await.0, 404);
        let cond = "PUT /b/mem/err/x HTTP/1.1\r\nHost: x\r\nIf-None-Match: *\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx";
        assert_eq!(request(addr, cond).await.0, 200);

        // apply_then_error must commit before returning the error.
        let rules = r#"{"rules":[{"id":"ate","match":{"key_prefix":"mem/ate/","method":"PUT"},"apply_then_error":true,"action":{"type":"error","status":500,"code":"InternalError"}}]}"#;
        let post = format!(
            "POST /_peer/rules HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            rules.len(),
            rules
        );
        assert_eq!(request(addr, &post).await.0, 200);
        let put = "PUT /b/mem/ate/x HTTP/1.1\r\nHost: x\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx";
        assert_eq!(request(addr, put).await.0, 500);
        let get = "GET /b/mem/ate/x HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
        let (st, _, body) = request(addr, get).await;
        assert_eq!(st, 200);
        assert_eq!(body, b"x");
    }
}
