//! EN-21 RustFS NIXL S3-over-RDMA delivery simulator for mocks3.
//!
//! Activated only when a request carries the signed `x-rustfs-nixl-agent`,
//! `x-rustfs-nixl-metadata` and `x-rustfs-nixl-buffer` headers produced by the
//! engine's NIXL transport (or `kvs3-nixl-stub` in tests).  The metadata JSON
//! supplies the client pid and registered regions; the buffer descriptor
//! (`dram:0:0x{addr}:{len}`) is validated against those regions and payloads
//! move through `process_vm_readv`/`process_vm_writev`, matching the RustFS
//! NIXL wire protocol without RDMA hardware.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::os::raw::{c_int, c_long, c_ulong};
use std::sync::Mutex;

use axum::http::HeaderMap;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Behavior {
    Deliver,
    Ignore,
    Refuse,
    LateWrite,
    Partial500,
    Short,
}

impl Behavior {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "deliver" => Some(Self::Deliver),
            "ignore" => Some(Self::Ignore),
            "refuse" => Some(Self::Refuse),
            "late_write" => Some(Self::LateWrite),
            "partial_500" => Some(Self::Partial500),
            "short" => Some(Self::Short),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RdmaRule {
    #[serde(default)]
    pub id: String,
    #[serde(default = "default_op")]
    pub op: String,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub key_prefix: Option<String>,
    #[serde(default = "default_behavior")]
    pub behavior: String,
    #[serde(default)]
    pub status: Option<u16>,
    #[serde(default)]
    pub delay_ms: Option<u64>,
}

fn default_op() -> String {
    "*".to_string()
}

fn default_behavior() -> String {
    "deliver".to_string()
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
pub struct RdmaSimDoc {
    #[serde(default)]
    pub rules: Vec<RdmaRule>,
    #[serde(default)]
    pub default_behavior: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RdmaPlan {
    pub behavior: Behavior,
    pub status: u16,
    pub delay_ms: u64,
}

pub struct RdmaSim {
    inner: Mutex<RdmaSimDoc>,
}

impl Default for RdmaSim {
    fn default() -> Self {
        Self::new()
    }
}

impl RdmaSim {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(RdmaSimDoc::default()),
        }
    }

    pub fn set_doc(&self, doc: RdmaSimDoc) {
        *self.inner.lock().unwrap() = doc;
    }

    pub fn doc_json(&self) -> Value {
        serde_json::to_value(&*self.inner.lock().unwrap()).unwrap_or(Value::Null)
    }

    pub fn clear(&self) {
        *self.inner.lock().unwrap() = RdmaSimDoc::default();
    }

    pub fn select(&self, op: &str, key: &str, fault_override: Option<&str>) -> RdmaPlan {
        let doc = self.inner.lock().unwrap();
        if let Some(raw) = fault_override {
            if let Some(b) = Behavior::parse(raw) {
                return RdmaPlan {
                    behavior: b,
                    status: 403,
                    delay_ms: if b == Behavior::LateWrite { 1000 } else { 0 },
                };
            }
        }
        for r in &doc.rules {
            let op_ok = r.op.is_empty() || r.op == "*" || r.op.eq_ignore_ascii_case(op);
            if !op_ok {
                continue;
            }
            if let Some(k) = &r.key {
                if k != key {
                    continue;
                }
            }
            if let Some(p) = &r.key_prefix {
                if !key.starts_with(p) {
                    continue;
                }
            }
            let behavior = Behavior::parse(&r.behavior).unwrap_or(Behavior::Deliver);
            return RdmaPlan {
                behavior,
                status: r.status.unwrap_or(if behavior == Behavior::Refuse {
                    403
                } else {
                    500
                }),
                delay_ms: r.delay_ms.unwrap_or(if behavior == Behavior::LateWrite {
                    1000
                } else {
                    0
                }),
            };
        }
        let default = doc
            .default_behavior
            .as_deref()
            .and_then(Behavior::parse)
            .unwrap_or(Behavior::Deliver);
        RdmaPlan {
            behavior: default,
            status: if default == Behavior::Refuse {
                403
            } else {
                500
            },
            delay_ms: if default == Behavior::LateWrite {
                1000
            } else {
                0
            },
        }
    }
}

#[derive(Debug, Clone)]
pub struct NixlTarget {
    pub agent: String,
    pub pid: i32,
    pub regions: Vec<(usize, usize)>,
    pub addr: usize,
    pub len: usize,
}

#[derive(Debug)]
pub struct RdmaError(pub String);

impl std::fmt::Display for RdmaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
}

pub fn has_nixl_headers(headers: &HeaderMap) -> bool {
    header_str(headers, "x-rustfs-nixl-buffer").is_some()
        || header_str(headers, "x-rustfs-nixl-metadata").is_some()
        || header_str(headers, "x-rustfs-nixl-agent").is_some()
}

pub fn parse_request(headers: &HeaderMap) -> Result<Option<NixlTarget>, RdmaError> {
    if !has_nixl_headers(headers) {
        return Ok(None);
    }
    let agent = header_str(headers, "x-rustfs-nixl-agent")
        .ok_or_else(|| RdmaError("missing x-rustfs-nixl-agent".into()))?;
    let metadata_b64 = header_str(headers, "x-rustfs-nixl-metadata")
        .ok_or_else(|| RdmaError("missing x-rustfs-nixl-metadata".into()))?;
    let buffer = header_str(headers, "x-rustfs-nixl-buffer")
        .ok_or_else(|| RdmaError("missing x-rustfs-nixl-buffer".into()))?;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(metadata_b64)
        .map_err(|e| RdmaError(format!("bad x-rustfs-nixl-metadata base64: {e}")))?;
    let md: Value = serde_json::from_slice(&raw)
        .map_err(|e| RdmaError(format!("bad x-rustfs-nixl-metadata json: {e}")))?;
    let pid = md
        .get("pid")
        .and_then(Value::as_i64)
        .filter(|p| *p > 0 && *p <= i32::MAX as i64)
        .ok_or_else(|| RdmaError("nixl metadata missing valid pid".into()))? as i32;
    let mut regions = Vec::new();
    if let Some(arr) = md.get("regions").and_then(Value::as_array) {
        for r in arr {
            let pair = r.as_array();
            if let Some(pair) = pair {
                if pair.len() == 2 {
                    if let (Some(a), Some(l)) = (pair[0].as_u64(), pair[1].as_u64()) {
                        if l > 0 {
                            regions.push((a as usize, l as usize));
                        }
                    }
                }
            }
        }
    }
    let parts: Vec<&str> = buffer.split(':').collect();
    if parts.len() != 4 || !parts[0].eq_ignore_ascii_case("dram") || parts[1] != "0" {
        return Err(RdmaError(format!(
            "unsupported x-rustfs-nixl-buffer {buffer:?} (expected dram:0:0xADDR:LEN)"
        )));
    }
    let addr_s = parts[2]
        .strip_prefix("0x")
        .or_else(|| parts[2].strip_prefix("0X"))
        .ok_or_else(|| RdmaError(format!("buffer address must be hex: {buffer:?}")))?;
    let addr = usize::from_str_radix(addr_s, 16)
        .map_err(|_| RdmaError(format!("bad buffer address: {buffer:?}")))?;
    let len = parts[3]
        .parse::<usize>()
        .map_err(|_| RdmaError(format!("bad buffer length: {buffer:?}")))?;
    if len == 0 {
        return Err(RdmaError("nixl buffer length must be > 0".into()));
    }
    let end = addr
        .checked_add(len)
        .ok_or_else(|| RdmaError("nixl buffer overflow".into()))?;
    let in_region = regions
        .iter()
        .any(|(ra, rl)| addr >= *ra && end <= ra.saturating_add(*rl));
    if !in_region {
        return Err(RdmaError(format!(
            "nixl buffer 0x{addr:x}+{len} outside registered regions {regions:?}"
        )));
    }
    Ok(Some(NixlTarget {
        agent: agent.to_string(),
        pid: pid as i32,
        regions,
        addr,
        len,
    }))
}

#[repr(C)]
struct IoVec {
    iov_base: *mut c_void,
    iov_len: usize,
}

extern "C" {
    fn process_vm_readv(
        pid: c_int,
        local_iov: *const IoVec,
        liovcnt: c_ulong,
        remote_iov: *const IoVec,
        riovcnt: c_ulong,
        flags: c_ulong,
    ) -> c_long;
    fn process_vm_writev(
        pid: c_int,
        local_iov: *const IoVec,
        liovcnt: c_ulong,
        remote_iov: *const IoVec,
        riovcnt: c_ulong,
        flags: c_ulong,
    ) -> c_long;
}

fn remote_iovec(addr: usize, len: usize) -> IoVec {
    IoVec {
        iov_base: addr as *mut c_void,
        iov_len: len,
    }
}

pub fn read_peer(target: &NixlTarget) -> Result<Vec<u8>, RdmaError> {
    let mut buf = vec![0u8; target.len];
    let mut done = 0usize;
    while done < target.len {
        let local = IoVec {
            iov_base: unsafe { buf.as_mut_ptr().add(done) as *mut c_void },
            iov_len: target.len - done,
        };
        let remote = remote_iovec(target.addr + done, target.len - done);
        let n = unsafe { process_vm_readv(target.pid, &local, 1, &remote, 1, 0) };
        if n <= 0 {
            return Err(RdmaError(format!(
                "process_vm_readv from pid {} failed: {}",
                target.pid,
                std::io::Error::last_os_error()
            )));
        }
        done += n as usize;
    }
    Ok(buf)
}

pub fn write_peer(target: &NixlTarget, bytes: &[u8]) -> Result<usize, RdmaError> {
    let want = bytes.len().min(target.len);
    let mut done = 0usize;
    while done < want {
        let local = IoVec {
            iov_base: bytes[done..].as_ptr() as *mut c_void,
            iov_len: want - done,
        };
        let remote = remote_iovec(target.addr + done, want - done);
        let n = unsafe { process_vm_writev(target.pid, &local, 1, &remote, 1, 0) };
        if n <= 0 {
            return Err(RdmaError(format!(
                "process_vm_writev to pid {} failed: {}",
                target.pid,
                std::io::Error::last_os_error()
            )));
        }
        done += n as usize;
    }
    Ok(done)
}

/// Build `x-amz-rdma-reply` + `x-amz-rdma-bytes-transferred` response headers.
pub fn rdma_reply_headers(bytes: usize) -> BTreeMap<String, String> {
    let mut h = BTreeMap::new();
    h.insert("x-amz-rdma-reply".to_string(), "200".to_string());
    h.insert(
        "x-amz-rdma-bytes-transferred".to_string(),
        bytes.to_string(),
    );
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(metadata: &str, buffer: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("x-rustfs-nixl-agent", "sim".parse().unwrap());
        h.insert("x-rustfs-nixl-metadata", metadata.parse().unwrap());
        h.insert("x-rustfs-nixl-buffer", buffer.parse().unwrap());
        h
    }

    #[test]
    fn parses_and_validates_registered_buffer() {
        let md = base64::engine::general_purpose::STANDARD
            .encode(br#"{"stub":1,"pid":42,"regions":[[4096,8192]]}"#);
        let t = parse_request(&headers(&md, "dram:0:0x1000:64"))
            .unwrap()
            .unwrap();
        assert_eq!(t.pid, 42);
        assert_eq!(t.addr, 4096);
        assert_eq!(t.len, 64);
        let err = parse_request(&headers(&md, "dram:0:0x3000:64")).unwrap_err();
        assert!(err.0.contains("outside registered"), "{err}");
        let err = parse_request(&headers(&md, "vram:0:0x1000:64")).unwrap_err();
        assert!(err.0.contains("unsupported"), "{err}");
        assert!(parse_request(&HeaderMap::new()).unwrap().is_none());
    }

    #[test]
    fn rules_select_behaviors_and_default() {
        let sim = RdmaSim::new();
        assert_eq!(sim.select("GET", "k", None).behavior, Behavior::Deliver);
        sim.set_doc(RdmaSimDoc {
            rules: vec![RdmaRule {
                id: "short".into(),
                op: "GET".into(),
                key: Some("k".into()),
                key_prefix: None,
                behavior: "short".into(),
                status: None,
                delay_ms: None,
            }],
            default_behavior: Some("ignore".into()),
        });
        assert_eq!(sim.select("GET", "k", None).behavior, Behavior::Short);
        assert_eq!(sim.select("GET", "other", None).behavior, Behavior::Ignore);
        assert_eq!(
            sim.select("GET", "other", Some("refuse")).behavior,
            Behavior::Refuse
        );
    }
}
