use crate::key_id_string;
use kvs3_common::s3::GetObject;
use kvs3_common::xxh3::{kv_mac_hex, xxh3_hex};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VerifyReason {
    Status,
    Len,
    Ns,
    Key,
    Parent,
    Xxh3,
    Mac,
    Slot,
}

impl VerifyReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            VerifyReason::Status => "status",
            VerifyReason::Len => "len",
            VerifyReason::Ns => "ns",
            VerifyReason::Key => "key",
            VerifyReason::Parent => "parent",
            VerifyReason::Xxh3 => "xxh3",
            VerifyReason::Mac => "mac",
            VerifyReason::Slot => "slot",
        }
    }
}

pub fn expected_parent_header(parent: &[u8]) -> Result<String, VerifyReason> {
    if parent.is_empty() {
        return Ok("-".to_string());
    }
    key_id_string(parent).ok_or(VerifyReason::Parent)
}

/// Verify all read success conditions before any slot write.
pub fn verify_get(
    resp: &GetObject,
    ns_id: &str,
    key_id: &str,
    parent: &[u8],
    row_bytes: usize,
    mac_key: Option<&[u8]>,
) -> Result<(), VerifyReason> {
    if resp.status != 200 {
        return Err(VerifyReason::Status);
    }
    if resp.chunked {
        return Err(VerifyReason::Len);
    }
    let content_length = resp
        .header("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .ok_or(VerifyReason::Len)?;
    if content_length != row_bytes {
        return Err(VerifyReason::Len);
    }
    if resp.header("x-amz-meta-kv-ns") != Some(ns_id) {
        return Err(VerifyReason::Ns);
    }
    if resp.header("x-amz-meta-kv-key") != Some(key_id) {
        return Err(VerifyReason::Key);
    }
    let expected_parent = expected_parent_header(parent)?;
    if resp.header("x-amz-meta-kv-parent") != Some(expected_parent.as_str()) {
        return Err(VerifyReason::Parent);
    }
    if resp.body.len() != row_bytes {
        return Err(VerifyReason::Len);
    }
    let expected_xxh3 = xxh3_hex(&resp.body);
    if resp.header("x-amz-meta-kv-xxh3") != Some(expected_xxh3.as_str()) {
        return Err(VerifyReason::Xxh3);
    }
    if let Some(key) = mac_key {
        let expected_mac = kv_mac_hex(key, ns_id, key_id, &expected_xxh3);
        if resp.header("x-amz-meta-kv-mac") != Some(expected_mac.as_str()) {
            return Err(VerifyReason::Mac);
        }
    } else if let Some(provided) = resp.header("x-amz-meta-kv-mac") {
        // A MAC header without a configured key cannot be verified.
        if provided.is_empty() {
            return Err(VerifyReason::Mac);
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests/verify.rs"]
mod tests;
