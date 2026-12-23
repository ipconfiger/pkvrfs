//! Snapshot wire format v2 (binary) with JSON backward compatibility.
//!
//! Layout (all integers little-endian):
//!   magic "KVS3SNP2" | flags u8 | seq u64 | keys u64 | built_at_ms u64 |
//!   ns_len u32 | ns bytes |
//!   if flags & 1:
//!     seed u64 | segment_length u32 | kind_len u32 | kind bytes |
//!     fp_len u32 | fp_len * u16
use base64::Engine as _;

use crate::fuse16::Fuse16;
use crate::proto::Snapshot;

pub const MAGIC: &[u8; 8] = b"KVS3SNP2";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedSnapshot {
    pub ns: String,
    pub seq: u64,
    pub keys: u64,
    pub built_at_ms: u64,
    /// kind, seed, segment_length, raw u16 fingerprints
    pub filter: Option<(String, u64, u32, Vec<u16>)>,
}

impl DecodedSnapshot {
    pub fn filter_obj(&self) -> Result<Option<Fuse16>, String> {
        match &self.filter {
            None => Ok(None),
            Some((kind, seed, seg, fps)) => {
                if kind != "fuse16" {
                    return Err(format!("unsupported snapshot filter kind {kind}"));
                }
                Fuse16::from_raw(*seed, *seg, fps.clone())
                    .map(Some)
                    .map_err(|e| e.to_string())
            }
        }
    }

    /// Consuming variant that moves the fingerprint buffer instead of cloning
    /// it (avoids a full 2-byte-per-fingerprint copy on snapshot apply).
    pub fn into_filter(self) -> Result<Option<Fuse16>, String> {
        match self.filter {
            None => Ok(None),
            Some((kind, seed, seg, fps)) => {
                if kind != "fuse16" {
                    return Err(format!("unsupported snapshot filter kind {kind}"));
                }
                Fuse16::from_raw(seed, seg, fps)
                    .map(Some)
                    .map_err(|e| e.to_string())
            }
        }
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
                Some((f.kind, f.seed, f.segment_length, u16s))
            }
        };
        return Ok(DecodedSnapshot {
            ns: snap.ns,
            seq: snap.seq,
            keys: snap.keys,
            built_at_ms: snap.built_at_ms,
            filter,
        });
    }
    let mut pos = MAGIC.len();
    let flags = take(body, &mut pos, 1)?[0];
    if flags & !1 != 0 {
        return Err("snapshot unknown flags".into());
    }
    let seq = get_u64(body, &mut pos)?;
    let keys = get_u64(body, &mut pos)?;
    let built_at_ms = get_u64(body, &mut pos)?;
    let ns_len = get_u32(body, &mut pos)? as usize;
    let ns = String::from_utf8(take(body, &mut pos, ns_len)?.to_vec())
        .map_err(|_| "snapshot ns utf8".to_string())?;
    let filter = if flags & 1 != 0 {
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
        Some((kind, seed, segment_length, fps))
    } else {
        None
    };
    Ok(DecodedSnapshot {
        ns,
        seq,
        keys,
        built_at_ms,
        filter,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fuse16::FilterSnapshot;

    fn sample() -> Snapshot {
        Snapshot {
            ns: "ns1".into(),
            seq: 7,
            keys: 3,
            built_at_ms: 99,
            filter: Some(FilterSnapshot {
                kind: "fuse16".into(),
                seed: 5,
                segment_length: 4,
                fingerprints: base64::engine::general_purpose::STANDARD.encode(
                    (0..20u16)
                        .flat_map(|v| v.to_le_bytes())
                        .collect::<Vec<u8>>(),
                ),
            }),
        }
    }

    #[test]
    fn binary_roundtrip_and_json_compat() {
        let s = sample();
        let bin = encode_snapshot_binary(&s).unwrap();
        let d = decode_snapshot_bytes(&bin).unwrap();
        assert_eq!(d.ns, "ns1");
        assert_eq!(d.seq, 7);
        let fps: Vec<u16> = (0..20).collect();
        assert_eq!(d.filter.clone().unwrap().3, fps);
        let d2 = decode_snapshot_bytes(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(d2.filter.unwrap().3, fps);
        // Raw-parts encoder produces the same payload as the Snapshot encoder.
        let f = Fuse16::from_raw(5, 4, fps.clone()).unwrap();
        let bin_parts = encode_snapshot_binary_parts("ns1", 7, 3, 99, Some(&f)).unwrap();
        assert_eq!(bin_parts, bin);
        assert_eq!(d.into_filter().unwrap().unwrap().fingerprints, fps);
        assert!(decode_snapshot_bytes(b"KVS3SNP2").is_err());
        assert!(decode_snapshot_bytes(b"{}").is_err());
    }
}
