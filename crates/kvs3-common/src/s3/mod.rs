pub mod endpoints;
pub mod http1;
pub mod memory;
pub mod row_get;
pub mod sigv4;
pub mod sigv4_verify;

use std::collections::BTreeMap;
use std::time::Duration;
use thiserror::Error;

/// Per-call options for object store operations (CP-02).
#[derive(Clone, Copy, Debug)]
pub struct CallOpts {
    /// Maximum response body bytes (for GET) or request body bytes (for PUT).
    pub max_body: usize,
    /// Override the store's total timeout for this call.
    pub timeout: Option<Duration>,
    /// Presigned request window `(signing_time_unix_s, valid_seconds)`.
    pub sign_window: Option<(u64, u32)>,
}

impl Default for CallOpts {
    fn default() -> Self {
        Self {
            max_body: http1::MAX_RESPONSE_BODY,
            timeout: None,
            sign_window: None,
        }
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum StoreError {
    #[error("http error: {0}")]
    Http(String),
    /// The request bytes may already have been written but no response was
    /// received. Non-idempotent callers must not blindly retry.
    #[error("request outcome uncertain: {0}")]
    Uncertain(String),
    #[error("timeout: {0}")]
    Timeout(String),
    #[error("chunked response is not supported")]
    Chunked,
    #[error("missing Content-Length in response")]
    MissingContentLength,
    #[error("short body: expected {expected}, got {got}")]
    ShortBody { expected: usize, got: usize },
    #[error("length mismatch: expected {expected}, got {got}")]
    LengthMismatch { expected: usize, got: usize },
    #[error("response body too large: {0}")]
    TooLarge(usize),
    #[error("header verification failed: {0}")]
    VerifyHeader(String),
    #[error("parse error: {0}")]
    Parse(String),
    #[error("status {status}: {code}")]
    Status { status: u16, code: String },
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("not writer")]
    NotWriter,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GetObject {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
    pub chunked: bool,
}

impl GetObject {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(|s| s.as_str())
    }
}

/// Expected metadata for a direct-to-slot S3 GET (zero-copy hot path).
///
/// All string fields are borrowed from per-object stack buffers in the engine
/// and the MAC key is pre-derived once from the configured secret, avoiding
/// per-GET heap allocations and SHA-256 secret hashing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetSpec<'a> {
    pub expected_len: usize,
    pub ns_id: &'a str,
    pub key_id: &'a str,
    pub parent: &'a str,
    pub mac_key: Option<[u8; 32]>,
}

/// Extra HTTP headers for a RustFS NIXL RDMA GET request. All three are
/// covered by the request's SigV4 signature.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RdmaHeaders {
    pub agent: String,
    pub metadata: String,
    pub buffer: String,
}

/// Result of HTTP response read directly into a caller buffer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IntoResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    /// Bounded error body (<= 64 KiB), only for non-200 responses.
    pub error_body: Vec<u8>,
    pub bytes_read: usize,
    /// Streaming xxh3 hex digest of the body (only for successful 200).
    pub xxh3: String,
    /// Body bytes were written into dst by the server's native RDMA transfer
    /// (HTTP body was empty; metadata came from response headers).
    pub rdma: bool,
    /// RDMA headers were attached but the server served the body over HTTP.
    pub rdma_fallback: bool,
    /// Server explicitly declined RDMA; the caller should retry plain HTTP.
    pub rdma_declined: bool,
}

/// One destination row for a ranged segment GET. The caller guarantees rows
/// are sorted by `abs_off`, non-overlapping, and lie inside the requested
/// absolute byte range.
pub struct RangeRowTarget<'a> {
    pub abs_off: u64,
    pub dst: &'a mut [u8],
}

/// Result of streaming a ranged GET into multiple row buffers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RangeIntoResult {
    /// Actual response status (206 for a served range, 200 when the server
    /// ignored Range and returned the whole object from offset 0).
    pub status: u16,
    /// Total response body bytes consumed from the HTTP stream (range length
    /// for 206, full object length for 200).
    pub bytes_read: u64,
    /// Per-row xxh3 hex digests (16 lowercase hex chars), in input order.
    pub row_xxh3: Vec<String>,
    /// Per-row byte counts written, in input order.
    pub row_bytes: Vec<usize>,
    /// True when the server returned 200 (Range ignored) and the client
    /// skipped from offset 0.
    pub range_ignored: bool,
}

/// Outcome of a direct-to-slot GET that may carry RDMA request headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetIntoOutcome {
    pub result: Result<IntoResponse, StoreError>,
    /// RDMA headers were sent and the outcome is uncertain: the server/NIC may
    /// still write into dst, so the slot must not be reused until a deferred
    /// release timeout has elapsed.
    pub uncertain: bool,
    /// RDMA headers were attached to the request.
    pub rdma_attempted: bool,
    /// Server declined or ignored RDMA (HTTP fallback was used or required).
    pub rdma_fallback: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PutObjectResult {
    pub status: u16,
    pub etag: Option<String>,
}

/// Result of initiating an S3 Multipart Upload.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateMultipartResult {
    pub status: u16,
    pub upload_id: Option<String>,
}

/// Classification of a RustFS NIXL RDMA UploadPart attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadPartRdmaResult {
    /// Server confirmed the native RDMA transfer completed and accepted the
    /// part: `x-amz-rdma-reply: 200`, matching byte count and an ETag.
    RdmaPartOk { etag: String },
    /// Server responded without completing an RDMA transfer (missing or
    /// non-200 RDMA reply, byte-count mismatch, missing ETag, or an HTTP 4xx).
    /// The response was fully received, so the source buffer is no longer
    /// being read and it is safe to abort the upload and fall back to HTTP.
    Declined { status: u16 },
    /// The outcome is uncertain (HTTP timeout, connection error/reset, HTTP
    /// 5xx, incomplete response, or local timeout). The server/NIC may still
    /// be reading the source buffer: the caller must wait for
    /// `transfer_timeout_ms + release_margin_ms` before reusing/releasing the
    /// slot or falling back.
    Uncertain { reason: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeleteError {
    pub key: String,
    pub code: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeleteResult {
    pub status: u16,
    pub deleted: Vec<String>,
    pub errors: Vec<DeleteError>,
}

/// Result of a conditional PUT (AV-02).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CondPut {
    Written { etag: String },
    Conflict,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListEntry {
    pub key: String,
    pub size: u64,
    pub etag: String,
    /// Last-Modified time in milliseconds since the Unix epoch, when the
    /// store reports it. Missing values are treated as "recent" by callers.
    pub last_modified: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListResult {
    pub status: u16,
    pub keys: Vec<ListEntry>,
    pub next_token: Option<String>,
}

#[async_trait::async_trait]
pub trait ObjectStore: Send + Sync {
    async fn get(&self, bucket: &str, key: &str) -> Result<GetObject, StoreError>;
    /// GET with per-call body limit / timeout. Default delegates to `get` so
    /// existing stores and tests keep compiling.
    async fn get_opts(
        &self,
        bucket: &str,
        key: &str,
        opts: &CallOpts,
    ) -> Result<GetObject, StoreError> {
        let _ = opts;
        self.get(bucket, key).await
    }
    async fn put(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
    ) -> Result<PutObjectResult, StoreError>;
    /// PUT with per-call body limit / timeout. Default delegates to `put`.
    async fn put_opts(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
        opts: &CallOpts,
    ) -> Result<PutObjectResult, StoreError> {
        let _ = opts;
        self.put(bucket, key, body, meta).await
    }
    /// Conditional PUT (If-Match semantics). `if_match` is the quoted ETag to
    /// match, or None for an unconditional write. Stores that do not support
    /// preconditions fall back to an unconditional PUT (status 200).
    /// Conditional PUT requiring the current ETag to match `etag` (AV-02).
    /// Stores that do not implement preconditions must return
    /// `StoreError::Unsupported` (never silently degrade to an unconditional
    /// write). `Conflict` does not mean the caller lost: a retried request may
    /// already have taken effect, so callers must read back and compare.
    async fn put_if_match(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
        etag: &str,
        o: &CallOpts,
    ) -> Result<CondPut, StoreError> {
        let _ = (bucket, key, body, meta, etag, o);
        Err(StoreError::Unsupported("put_if_match".into()))
    }
    /// Conditional create requiring the key to be absent (AV-02).
    async fn put_if_absent(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
        o: &CallOpts,
    ) -> Result<CondPut, StoreError> {
        let _ = (bucket, key, body, meta, o);
        Err(StoreError::Unsupported("put_if_absent".into()))
    }

    /// Legacy conditional/PUT helper retained for older callers. The default
    /// is NOT allowed to silently downgrade to an unconditional write (AV-02);
    /// stores must implement it explicitly.
    async fn put_conditional(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
        if_match: Option<&str>,
    ) -> Result<PutObjectResult, StoreError> {
        let _ = (bucket, key, body, meta, if_match);
        Err(StoreError::Unsupported("put_conditional".into()))
    }
    async fn head(&self, bucket: &str, key: &str) -> Result<GetObject, StoreError>;
    async fn delete_objects(
        &self,
        bucket: &str,
        keys: &[String],
    ) -> Result<DeleteResult, StoreError>;
    /// DeleteObjects with per-call options (AV-04 presigned delete window).
    async fn delete_objects_opts(
        &self,
        bucket: &str,
        keys: &[String],
        opts: &CallOpts,
    ) -> Result<DeleteResult, StoreError> {
        let _ = opts;
        self.delete_objects(bucket, keys).await
    }
    async fn list(
        &self,
        bucket: &str,
        prefix: Option<&str>,
        max_keys: Option<u32>,
        continuation_token: Option<&str>,
    ) -> Result<ListResult, StoreError>;
}
