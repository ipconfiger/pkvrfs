pub mod http1;
pub mod memory;
pub mod sigv4;
pub mod sigv4_verify;

use std::collections::BTreeMap;
use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum StoreError {
    #[error("http error: {0}")]
    Http(String),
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
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PutObjectResult {
    pub status: u16,
    pub etag: Option<String>,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListEntry {
    pub key: String,
    pub size: u64,
    pub etag: String,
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
    async fn put(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
    ) -> Result<PutObjectResult, StoreError>;
    /// Conditional PUT (If-Match semantics). `if_match` is the quoted ETag to
    /// match, or None for an unconditional write. Stores that do not support
    /// preconditions fall back to an unconditional PUT (status 200).
    async fn put_conditional(
        &self,
        bucket: &str,
        key: &str,
        body: &[u8],
        meta: &BTreeMap<String, String>,
        if_match: Option<&str>,
    ) -> Result<PutObjectResult, StoreError> {
        let _ = if_match;
        self.put(bucket, key, body, meta).await
    }
    async fn head(&self, bucket: &str, key: &str) -> Result<GetObject, StoreError>;
    async fn delete_objects(
        &self,
        bucket: &str,
        keys: &[String],
    ) -> Result<DeleteResult, StoreError>;
    async fn list(
        &self,
        bucket: &str,
        prefix: Option<&str>,
        max_keys: Option<u32>,
        continuation_token: Option<&str>,
    ) -> Result<ListResult, StoreError>;
}
