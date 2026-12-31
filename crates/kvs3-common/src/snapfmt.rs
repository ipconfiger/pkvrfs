//! Snapshot wire format v2 (binary) with JSON backward compatibility.
//!
//! Layout (all integers little-endian):
//!   magic "KVS3SNP2" | flags u8 | seq u64 | keys u64 | built_at_ms u64 |
//!   ns_len u32 | ns bytes |
//!   if flags & 2 (bf16 format):
//!     timeline u64 | filter section | crc32 u32 over all preceding bytes
//!   else if flags & 1 (legacy fuse16):
//!     filter section
//!
//! Filter section: seed u64 | segment_length u32 | kind_len u32 | kind bytes |
//! fp_len u32 | fp_len * u16.
//! flags bit0 = filter present; bit1 = bf16 format (also requires bit0).
use base64::Engine as _;

use crate::bf16::Bf16;
use crate::fuse16::Fuse16;
use crate::key::KeyId;
use crate::proto::Snapshot;

pub const MAGIC: &[u8; 8] = b"KVS3SNP2";

/// Shared snapshot filter: legacy fuse16 (kid strings) or CP-05 bf16 (raw keys).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Filter {
    Fuse16(Fuse16),
    Bf16(Bf16),
}

impl Filter {
    pub fn kind(&self) -> &'static str {
        match self {
            Filter::Fuse16(_) => "fuse16",
            Filter::Bf16(_) => "bf16",
        }
    }

    pub fn from_parts(
        kind: &str,
        seed: u64,
        segment_length: u32,
        fps: Vec<u16>,
    ) -> Result<Self, String> {
        match kind {
            "fuse16" => Fuse16::from_raw(seed, segment_length, fps)
                .map(Filter::Fuse16)
                .map_err(|e| e.to_string()),
            "bf16" => Bf16::from_raw(seed, segment_length, fps)
                .map(Filter::Bf16)
                .map_err(|e| e.to_string()),
            other => Err(format!("unsupported snapshot filter kind {other}")),
        }
    }

    /// Check a kid byte slice (canonical kids hit bf16 via strict parsing;
    /// non-canonical kids never hit bf16).
    pub fn contains_kid_bytes(&self, kid: &[u8]) -> bool {
        match self {
            Filter::Fuse16(f) => f.contains(kid),
            Filter::Bf16(b) => std::str::from_utf8(kid)
                .ok()
                .and_then(|s| KeyId::parse_kid(s).ok())
                .is_some_and(|id| b.contains(&id.0)),
        }
    }

    /// Check raw offload key bytes (bf16 requires exact 36-byte key).
    pub fn contains_raw(&self, raw: &[u8]) -> bool {
        match self {
            Filter::Fuse16(f) => crate::key::key_id_from_offload(raw)
                .map(|kid| f.contains(kid.as_bytes()))
                .unwrap_or(false),
            Filter::Bf16(b) => {
                if raw.len() != 36 {
                    return false;
                }
                let mut key = [0u8; 36];
                key.copy_from_slice(raw);
                b.contains(&key)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedSnapshot {
    pub ns: String,
    pub seq: u64,
    pub keys: u64,
    pub built_at_ms: u64,
    /// Snapshot timeline (0 for legacy fuse16/json snapshots).
    pub timeline: u64,
    pub filter: Option<Filter>,
}

impl DecodedSnapshot {
    pub fn filter_obj(&self) -> Result<Option<Filter>, String> {
        Ok(self.filter.clone())
    }

    /// Consuming variant that moves the fingerprint buffer instead of cloning.
    pub fn into_filter(self) -> Result<Option<Filter>, String> {
        Ok(self.filter)
    }
}

fn put_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}
fn put_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

/// Encode snapshot v2 binary directly from raw Fuse16 fingerprints without
/// producing/decoding an intermediate base64 string (used by kvcat background
/// snapshot builds at 1M+ key scale).
pub fn encode_snapshot_binary_parts(
    ns: &str,
    seq: u64,
    keys: u64,
    built_at_ms: u64,
    filter: Option<&Fuse16>,
) -> Result<Vec<u8>, String> {
    let filt_len = filter
        .map(|f| 8 + 4 + 4 + "fuse16".len() + 4 + f.fingerprints.len() * 2)
        .unwrap_or(0);
    let mut out = Vec::with_capacity(8 + 1 + 8 + 8 + 8 + 4 + ns.len() + filt_len);
    out.extend_from_slice(MAGIC);
    out.push(if filter.is_some() { 1 } else { 0 });
    put_u64(&mut out, seq);
    put_u64(&mut out, keys);
    put_u64(&mut out, built_at_ms);
    put_u32(&mut out, ns.len() as u32);
    out.extend_from_slice(ns.as_bytes());
    if let Some(f) = filter {
        put_u64(&mut out, f.seed);
        put_u32(&mut out, f.segment_length);
        put_u32(&mut out, "fuse16".len() as u32);
        out.extend_from_slice(b"fuse16");
        put_u32(&mut out, f.fingerprints.len() as u32);
        for v in &f.fingerprints {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    Ok(out)
}

pub fn encode_snapshot_binary(snap: &Snapshot) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    let has_filter = snap.filter.is_some();
    out.push(if has_filter { 1 } else { 0 });
    put_u64(&mut out, snap.seq);
    put_u64(&mut out, snap.keys);
    put_u64(&mut out, snap.built_at_ms);
    put_u32(&mut out, snap.ns.len() as u32);
    out.extend_from_slice(snap.ns.as_bytes());
    if let Some(f) = &snap.filter {
        let raw = base64::engine::general_purpose::STANDARD
            .decode(f.fingerprints.as_bytes())
            .map_err(|e| format!("filter fingerprints base64: {e}"))?;
        if raw.len() % 2 != 0 {
            return Err("filter fingerprints odd length".into());
        }
        let mut u16s = Vec::with_capacity(raw.len() / 2);
        for chunk in raw.as_chunks::<2>().0 {
            u16s.push(u16::from_le_bytes(*chunk));
        }
        put_u64(&mut out, f.seed);
        put_u32(&mut out, f.segment_length);
        put_u32(&mut out, f.kind.len() as u32);
        out.extend_from_slice(f.kind.as_bytes());
        put_u32(&mut out, u16s.len() as u32);
        for v in &u16s {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    Ok(out)
}

/// Encode a CP-05 bf16 snapshot (§3.2 (6)): flags 0b11, timeline after ns,
/// bf16 filter and trailing crc32 over all preceding bytes. Byte-compatible
/// with kvcat's encode_snapshot_bf16.
pub fn encode_snapshot_bf16(
    ns: &str,
    seq: u64,
    keys: u64,
    built_at_ms: u64,
    timeline: u64,
    filter: &Bf16,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.push(0b11);
    put_u64(&mut out, seq);
    put_u64(&mut out, keys);
    put_u64(&mut out, built_at_ms);
    put_u32(&mut out, ns.len() as u32);
    out.extend_from_slice(ns.as_bytes());
    put_u64(&mut out, timeline);
    put_u64(&mut out, filter.seed);
    put_u32(&mut out, filter.segment_length);
    put_u32(&mut out, 4);
    out.extend_from_slice(b"bf16");
    put_u32(&mut out, filter.fps.len() as u32);
    for fp in &filter.fps {
        out.extend_from_slice(&fp.to_le_bytes());
    }
    let crc = crc32fast::hash(&out);
    put_u32(&mut out, crc);
    out
}

fn take<'a>(body: &'a [u8], pos: &mut usize, n: usize) -> Result<&'a [u8], String> {
    let end = pos
        .checked_add(n)
        .ok_or_else(|| "snapshot overflow".to_string())?;
    if end > body.len() {
        return Err("snapshot truncated".into());
    }
    let s = &body[*pos..end];
    *pos = end;
    Ok(s)
}
fn get_u32(body: &[u8], pos: &mut usize) -> Result<u32, String> {
    let b = take(body, pos, 4)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}
fn get_u64(body: &[u8], pos: &mut usize) -> Result<u64, String> {
    let b = take(body, pos, 8)?;
    Ok(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

pub fn decode_snapshot_bytes(body: &[u8]) -> Result<DecodedSnapshot, String> {
    if !body.starts_with(MAGIC) {
        let snap: Snapshot =
            serde_json::from_slice(body).map_err(|e| format!("snapshot json: {e}"))?;
        let filter = match snap.filter {
            None => None,
            Some(f) => {
                let raw = base64::engine::general_purpose::STANDARD
                    .decode(f.fingerprints.as_bytes())
                    .map_err(|e| format!("filter fingerprints base64: {e}"))?;
                if raw.len() % 2 != 0 {
                    return Err("filter fingerprints odd length".into());
                }
                let mut u16s = Vec::with_capacity(raw.len() / 2);
                for chunk in raw.as_chunks::<2>().0 {
                    u16s.push(u16::from_le_bytes(*chunk));
                }
                Some(Filter::from_parts(&f.kind, f.seed, f.segment_length, u16s)?)
            }
        };
        return Ok(DecodedSnapshot {
            ns: snap.ns,
            seq: snap.seq,
            keys: snap.keys,
            built_at_ms: snap.built_at_ms,
            timeline: 0,
            filter,
        });
    }
    let mut pos = MAGIC.len();
    let flags = take(body, &mut pos, 1)?[0];
    if flags & !0b11 != 0 {
        return Err("snapshot unknown flags".into());
    }
    let bf16_format = flags & 0b10 != 0;
    if bf16_format && flags & 0b01 == 0 {
        return Err("snapshot unknown flags".into());
    }
    let seq = get_u64(body, &mut pos)?;
    let keys = get_u64(body, &mut pos)?;
    let built_at_ms = get_u64(body, &mut pos)?;
    let ns_len = get_u32(body, &mut pos)? as usize;
    let ns = String::from_utf8(take(body, &mut pos, ns_len)?.to_vec())
        .map_err(|_| "snapshot ns utf8".to_string())?;
    let timeline = if bf16_format {
        get_u64(body, &mut pos)?
    } else {
        0
    };
    let filter = if flags & 0b01 != 0 {
        let seed = get_u64(body, &mut pos)?;
        let segment_length = get_u32(body, &mut pos)?;
        let kind_len = get_u32(body, &mut pos)? as usize;
        let kind = String::from_utf8(take(body, &mut pos, kind_len)?.to_vec())
            .map_err(|_| "snapshot filter kind utf8".to_string())?;
        let fp_len = get_u32(body, &mut pos)? as usize;
        let raw = take(body, &mut pos, fp_len.checked_mul(2).ok_or("fp overflow")?)?;
        let mut fps = Vec::with_capacity(fp_len);
        for chunk in raw.as_chunks::<2>().0 {
            fps.push(u16::from_le_bytes(*chunk));
        }
        if bf16_format && kind != "bf16" {
            return Err(format!("snapshot bf16 format with filter kind {kind}"));
        }
        Some(Filter::from_parts(&kind, seed, segment_length, fps)?)
    } else {
        None
    };
    if bf16_format {
        let stored = get_u32(body, &mut pos)?;
        if pos != body.len() {
            return Err("snapshot trailing bytes".into());
        }
        let crc_end = pos - 4;
        let actual = crc32fast::hash(&body[..crc_end]);
        if actual != stored {
            return Err("snapshot crc32 mismatch".into());
        }
    } else if pos != body.len() {
        return Err("snapshot trailing bytes".into());
    }
    Ok(DecodedSnapshot {
        ns,
        seq,
        keys,
        built_at_ms,
        timeline,
        filter,
    })
}

#[cfg(test)]
#[path = "tests/snapfmt.rs"]
mod tests;
