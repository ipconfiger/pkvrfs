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
    #[error("chunked response is not supported")]
    Chunked,
    #[error("missing Content-Length in response")]
    MissingContentLength,
    #[error("short body: expected {expected}, got {got}")]
    ShortBody { expected: usize, got: usize },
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
