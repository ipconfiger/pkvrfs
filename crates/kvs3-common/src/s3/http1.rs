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
    DeleteResult, GetObject, ListEntry, ListResult, ObjectStore, PutObjectResult, StoreError,
};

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
    #[error("http parse error: {0}")]
    Parse(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

pub struct HttpClient {
    pool: Mutex<BTreeMap<String, Vec<TcpStream>>>,
    max_idle_per_host: usize,
}

impl Default for HttpClient {
    fn default() -> Self {
        Self::new(8)
    }
}

impl HttpClient {
    pub fn new(max_idle_per_host: usize) -> Self {
        Self {
            pool: Mutex::new(BTreeMap::new()),
            max_idle_per_host,
        }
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
        let target = if query.is_empty() {
            path
        } else {
            format!("{path}?{query}")
        };
        let mut head = String::new();
        head.push_str(&format!("{method} {target} HTTP/1.1\r\n"));
        let mut has_host = false;
        let mut has_length = false;
        let mut has_connection = false;
        for (k, v) in headers {
            let lower = k.to_ascii_lowercase();
            if lower == "host" {
                has_host = true;
            }
            if lower == "content-length" {
                has_length = true;
            }
            if lower == "connection" {
                has_connection = true;
            }
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        if !has_host {
            head.push_str(&format!("Host: {authority}\r\n"));
        }
        if !has_length {
            if let Some(b) = body {
                head.push_str(&format!("Content-Length: {}\r\n", b.len()));
            }
        }
        if !has_connection {
            head.push_str("Connection: keep-alive\r\n");
        }
        head.push_str("\r\n");

        let mut last_err: Option<HttpError> = None;
        let mut force_fresh = false;
        for attempt in 0..2 {
            let (mut stream, from_pool) = {
                let pooled = if force_fresh {
                    None
                } else {
                    let mut pool = self.pool.lock().await;
                    pool.get_mut(&authority).and_then(|v| v.pop())
                };
                if let Some(s) = pooled {
                    (s, true)
                } else {
                    let connect = TcpStream::connect(&authority);
                    let s = tokio::time::timeout(Duration::from_secs(10), connect)
                        .await
                        .map_err(|_| {
                            HttpError::Connect(format!("timeout connecting to {authority}"))
                        })?
                        .map_err(|e| HttpError::Connect(e.to_string()))?;
                    let _ = s.set_nodelay(true);
                    (s, false)
                }
            };

            let write_result = async {
                stream
                    .write_all(head.as_bytes())
                    .await
                    .map_err(|e| HttpError::Io(e.to_string()))?;
                if let Some(b) = body {
                    stream
                        .write_all(b)
                        .await
                        .map_err(|e| HttpError::Io(e.to_string()))?;
                }
                stream
                    .flush()
                    .await
                    .map_err(|e| HttpError::Io(e.to_string()))?;
                read_response(&mut stream, method == "HEAD").await
            }
            .await;

            match write_result {
                Ok(resp) => {
                    let close = resp
                        .headers
                        .get("connection")
                        .map(|v| v.to_ascii_lowercase().contains("close"))
                        .unwrap_or(false)
                        || resp.headers.contains_key("transfer-encoding");
                    if !close && self.max_idle_per_host > 0 {
                        let mut pool = self.pool.lock().await;
                        let entry = pool.entry(authority.clone()).or_default();
                        if entry.len() < self.max_idle_per_host {
                            entry.push(stream);
                        }
                    }
                    return Ok(resp);
                }
                Err(e) => {
                    if from_pool && attempt == 0 {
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

async fn read_response(stream: &mut TcpStream, is_head: bool) -> Result<RawResponse, HttpError> {
    let mut buf: Vec<u8> = Vec::with_capacity(8192);
    let mut tmp = [0u8; 8192];
    let header_end;
    loop {
        let n = stream
            .read(&mut tmp)
            .await
            .map_err(|e| HttpError::Io(e.to_string()))?;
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
    let mut header_storage = [httparse::EMPTY_HEADER; 128];
    let mut parsed = httparse::Response::new(&mut header_storage);
    let status = match parsed.parse(&buf[..header_end + 4]) {
        Ok(httparse::Status::Complete(_)) => parsed.code.unwrap_or(0),
        Ok(httparse::Status::Partial) => return Err(HttpError::Parse("partial response".into())),
        Err(e) => return Err(HttpError::Parse(e.to_string())),
    };
    let mut headers = BTreeMap::new();
    for h in parsed.headers.iter() {
        let name = h.name.to_ascii_lowercase();
        let value = String::from_utf8_lossy(h.value).trim().to_string();
        headers.insert(name, value);
    }
    if let Some(te) = headers.get("transfer-encoding") {
        if te.to_ascii_lowercase().contains("chunked") {
            return Err(HttpError::Chunked);
        }
    }
    let content_length = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok());
    let no_body = is_head || (100..200).contains(&status) || status == 204 || status == 304;
    let mut body = Vec::new();
    if no_body {
        return Ok(RawResponse {
            status,
            headers,
            body,
        });
    }
    let Some(expected) = content_length else {
        return Err(HttpError::MissingContentLength);
    };
    let body_start = header_end + 4;
    let have = buf.len().saturating_sub(body_start);
    body = Vec::with_capacity(expected.min(1 << 30));
    if have >= expected {
        body.extend_from_slice(&buf[body_start..body_start + expected]);
    } else {
        body.extend_from_slice(&buf[body_start..]);
        let mut remaining = expected - body.len();
        let mut chunk = vec![0u8; 65536];
        while remaining > 0 {
            let limit = remaining.min(chunk.len());
            let n = stream
                .read(&mut chunk[..limit])
                .await
                .map_err(|e| HttpError::Io(e.to_string()))?;
            if n == 0 {
                return Err(HttpError::ShortBody {
                    expected,
                    got: body.len(),
                });
            }
            body.extend_from_slice(&chunk[..n]);
            remaining -= n;
        }
    }
    Ok(RawResponse {
        status,
        headers,
        body,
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
    let mut key = String::new();
    let mut code = String::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_string();
                if name == "Deleted" || name == "Error" {
                    section = name;
                    key.clear();
                    code.clear();
                }
            }
            Ok(Event::Text(e)) => {
                if !section.is_empty() {
                    let text = e
                        .unescape()
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| String::from_utf8_lossy(e.as_ref()).to_string());
                    if key.is_empty() && !text.is_empty() {
                        key = text;
                    } else if section == "Error" && code.is_empty() && !text.is_empty() {
                        code = text;
                    }
                }
            }
            Ok(Event::End(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).to_string();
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
                    key.clear();
                    code.clear();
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

fn http_err_to_store(e: HttpError) -> StoreError {
    match e {
        HttpError::Chunked => StoreError::Chunked,
        HttpError::MissingContentLength => StoreError::MissingContentLength,
        HttpError::ShortBody { expected, got } => StoreError::ShortBody { expected, got },
        HttpError::Parse(s) => StoreError::Parse(s),
        other => StoreError::Http(other.to_string()),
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
}

/// S3 client over the minimal HTTP/1.1 transport with SigV4 signing.
pub struct S3Store {
    client: Arc<HttpClient>,
    endpoints: Vec<String>,
    region: String,
    creds: Credentials,
    rr: AtomicUsize,
}

impl S3Store {
    pub fn new(
        endpoints: Vec<String>,
        _bucket: impl Into<String>,
        region: impl Into<String>,
        creds: Credentials,
    ) -> Self {
        Self {
            client: Arc::new(HttpClient::default()),
            endpoints,
            region: region.into(),
            creds,
            rr: AtomicUsize::new(0),
        }
    }

    fn endpoint(&self) -> String {
        let n = self.endpoints.len();
        let i = self.rr.fetch_add(1, Ordering::Relaxed) % n;
        self.endpoints[i].trim_end_matches('/').to_string()
    }

    fn signed_headers(
        &self,
        method: &str,
        raw_path: &str,
        query: &str,
        endpoint: &str,
        extra: BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        let authority = endpoint
            .strip_prefix("http://")
            .unwrap_or(endpoint)
            .to_string();
        let mut headers = BTreeMap::new();
        headers.insert("host".to_string(), authority);
        headers.insert(
            "x-amz-content-sha256".to_string(),
            "UNSIGNED-PAYLOAD".to_string(),
        );
        for (k, v) in extra {
            headers.insert(k, v);
        }
        let amz = sigv4::amz_date_now();
        sigv4::sign_request(
            method,
            raw_path,
            query,
            &mut headers,
            "UNSIGNED-PAYLOAD",
            &self.creds,
            &self.region,
            "s3",
            &amz,
        );
        headers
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
        let encoded = sigv4::canonical_uri(&raw_path);
        let mut last_err = None;
        let attempts = self.endpoints.len();
        for _ in 0..attempts {
            let endpoint = self.endpoint();
            let headers = self.signed_headers(method, &raw_path, query, &endpoint, extra.clone());
            let url = if query.is_empty() {
                format!("{endpoint}{encoded}")
            } else {
                format!("{endpoint}{encoded}?{query}")
            };
            match self.client.request(method, &url, &headers, body).await {
                Ok(resp) => return Ok(resp),
                Err(e) => last_err = Some(http_err_to_store(e)),
            }
        }
        Err(last_err.unwrap_or_else(|| StoreError::Http("no endpoint".into())))
    }

    async fn call_bucket(
        &self,
        method: &str,
        bucket: &str,
        query: &str,
        extra: BTreeMap<String, String>,
        body: Option<&[u8]>,
    ) -> Result<RawResponse, StoreError> {
        let raw_path = format!("/{bucket}");
        let encoded = sigv4::canonical_uri(&raw_path);
        let mut last_err = None;
        let attempts = self.endpoints.len();
        for _ in 0..attempts {
            let endpoint = self.endpoint();
            let headers = self.signed_headers(method, &raw_path, query, &endpoint, extra.clone());
            let url = format!("{endpoint}{encoded}?{query}");
            match self.client.request(method, &url, &headers, body).await {
                Ok(resp) => return Ok(resp),
                Err(e) => last_err = Some(http_err_to_store(e)),
            }
        }
        Err(last_err.unwrap_or_else(|| StoreError::Http("no endpoint".into())))
    }
}

#[async_trait]
impl ObjectStore for S3Store {
    async fn get(&self, bucket: &str, key: &str) -> Result<GetObject, StoreError> {
        let resp = self
            .call("GET", bucket, key, "", BTreeMap::new(), None)
            .await?;
        Ok(GetObject {
            status: resp.status,
            headers: resp.headers,
            body: resp.body,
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
        let resp = self.call("PUT", bucket, key, "", extra, Some(body)).await?;
        Ok(PutObjectResult {
            status: resp.status,
            etag: resp.headers.get("etag").cloned(),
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
            .call_bucket("POST", bucket, &query, extra, Some(&body))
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
            .call_bucket("GET", bucket, &query, BTreeMap::new(), None)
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

#[cfg(test)]
mod tests {
    use super::*;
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
}
