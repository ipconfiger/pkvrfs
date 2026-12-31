//! v2 codecs: WAL/checkpoint segment bodies and record payloads (CP-10).

use std::io::Read;

use super::format::{ObjRec, OBJREC_SIZE};
use super::wal::{WalHeader, WalRecord};

pub const MAX_DECOMPRESSED: u64 = 64 * 1024 * 1024;
pub const CKPT_MAGIC: &[u8; 8] = b"KVS3CKP2";

fn crc32(data: &[u8]) -> u32 {
    crc32fast::hash(data)
}

pub fn encode_wal_body(hdr: &WalHeader, records: &[WalRecord]) -> Result<(Vec<u8>, u32), String> {
    let mut raw = Vec::new();
    for r in records {
        raw.extend_from_slice(&r.encode()?);
    }
    let comp = zstd::stream::encode_all(raw.as_slice(), 3).map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(64 + comp.len() + 4);
    out.extend_from_slice(&hdr.encode());
    out.extend_from_slice(&comp);
    let tail_crc = crc32(&out);
    out.extend_from_slice(&tail_crc.to_le_bytes());
    Ok((out, tail_crc))
}

fn zstd_decode_limited(comp: &[u8]) -> Result<Vec<u8>, String> {
    let dec = zstd::stream::read::Decoder::new(comp).map_err(|e| e.to_string())?;
    let mut limited = dec.take(MAX_DECOMPRESSED + 1);
    let mut raw = Vec::new();
    limited.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    if raw.len() as u64 > MAX_DECOMPRESSED {
        return Err("decompressed WAL exceeds 64 MiB".into());
    }
    Ok(raw)
}

pub fn decode_wal_body(body: &[u8]) -> Result<(WalHeader, Vec<WalRecord>, u32), String> {
    if body.len() < 64 + 4 {
        return Err("WAL body truncated".into());
    }
    let (without_crc, crc_bytes) = body.split_at(body.len() - 4);
    let stored_crc = u32::from_le_bytes(crc_bytes.try_into().unwrap());
    if crc32(without_crc) != stored_crc {
        return Err("WAL crc mismatch".into());
    }
    let hdr = WalHeader::decode(&body[..64])?;
    if hdr.format != 1 {
        return Err(format!("unsupported WAL format {}", hdr.format));
    }
    if hdr.min_reader > 1 {
        return Err(format!(
            "WAL min_reader {} is newer than supported 1",
            hdr.min_reader
        ));
    }
    if hdr.features != 0 {
        return Err(format!("unknown WAL features {}", hdr.features));
    }
    let raw = zstd_decode_limited(&body[64..body.len() - 4])?;
    let mut records = Vec::new();
    let mut off = 0usize;
    while off < raw.len() {
        let (rec, used) = WalRecord::decode(&raw[off..])?;
        if used == 0 {
            return Err("zero-length WAL record".into());
        }
        records.push(rec);
        off += used;
    }
    if records.len() as u32 != hdr.records {
        return Err(format!(
            "WAL record count {} != header {}",
            records.len(),
            hdr.records
        ));
    }
    Ok((hdr, records, stored_crc))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CkptHeader {
    pub format: u16,
    pub min_reader: u16,
    pub features: u32,
    pub writer_epoch: u64,
    pub base_seq: u64,
    pub count: u32,
    pub shard: u8,
    pub rec_size: u8,
    pub ext_len: u32,
}

impl CkptHeader {
    pub fn encode(&self) -> [u8; 64] {
        let mut h = [0u8; 64];
        h[..8].copy_from_slice(CKPT_MAGIC);
        h[8..10].copy_from_slice(&self.format.to_le_bytes());
        h[10..12].copy_from_slice(&self.min_reader.to_le_bytes());
        h[12..16].copy_from_slice(&self.features.to_le_bytes());
        h[16..24].copy_from_slice(&self.writer_epoch.to_le_bytes());
        h[24..32].copy_from_slice(&self.base_seq.to_le_bytes());
        h[32..36].copy_from_slice(&self.count.to_le_bytes());
        h[36] = self.shard;
        h[37] = self.rec_size;
        h[40..44].copy_from_slice(&self.ext_len.to_le_bytes());
        h
    }
    pub fn decode(h: &[u8]) -> Result<Self, String> {
        if h.len() < 64 || &h[..8] != CKPT_MAGIC {
            return Err("bad checkpoint header".into());
        }
        let u16_at = |o: usize| u16::from_le_bytes(h[o..o + 2].try_into().unwrap());
        let u32_at = |o: usize| u32::from_le_bytes(h[o..o + 4].try_into().unwrap());
        let u64_at = |o: usize| u64::from_le_bytes(h[o..o + 8].try_into().unwrap());
        Ok(Self {
            format: u16_at(8),
            min_reader: u16_at(10),
            features: u32_at(12),
            writer_epoch: u64_at(16),
            base_seq: u64_at(24),
            count: u32_at(32),
            shard: h[36],
            rec_size: h[37],
            ext_len: u32_at(40),
        })
    }
}

pub fn encode_checkpoint(
    hdr: &CkptHeader,
    recs: &[ObjRec],
    ext: &[u8],
) -> Result<(Vec<u8>, u32), String> {
    let mut raw = Vec::new();
    for r in recs {
        raw.extend_from_slice(&r.encode());
    }
    raw.extend_from_slice(ext);
    let mut h2 = hdr.clone();
    h2.count = recs.len() as u32;
    h2.rec_size = OBJREC_SIZE as u8;
    h2.ext_len = ext.len() as u32;
    let comp = zstd::stream::encode_all(raw.as_slice(), 3).map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(64 + comp.len() + 4);
    out.extend_from_slice(&h2.encode());
    out.extend_from_slice(&comp);
    let tail_crc = crc32(&out);
    out.extend_from_slice(&tail_crc.to_le_bytes());
    Ok((out, tail_crc))
}

pub fn decode_checkpoint(body: &[u8]) -> Result<(CkptHeader, Vec<ObjRec>, Vec<u8>, u32), String> {
    if body.len() < 68 {
        return Err("checkpoint body truncated".into());
    }
    let (without_crc, crc_bytes) = body.split_at(body.len() - 4);
    let stored = u32::from_le_bytes(crc_bytes.try_into().unwrap());
    if crc32(without_crc) != stored {
        return Err("checkpoint crc mismatch".into());
    }
    let hdr = CkptHeader::decode(&body[..64])?;
    if hdr.format != 1 || hdr.rec_size as usize != OBJREC_SIZE {
        return Err("unsupported checkpoint header".into());
    }
    if hdr.min_reader > 1 {
        return Err(format!(
            "checkpoint min_reader {} is newer than supported 1",
            hdr.min_reader
        ));
    }
    if hdr.features != 0 {
        return Err(format!("unknown checkpoint features {}", hdr.features));
    }
    let raw = zstd_decode_limited(&body[64..body.len() - 4])?;
    let need = hdr.count as usize * OBJREC_SIZE + hdr.ext_len as usize;
    if raw.len() != need {
        return Err(format!("checkpoint payload {} != {need}", raw.len()));
    }
    let mut recs = Vec::with_capacity(hdr.count as usize);
    for i in 0..hdr.count as usize {
        recs.push(ObjRec::decode(
            &raw[i * OBJREC_SIZE..(i + 1) * OBJREC_SIZE],
        )?);
    }
    let ext = raw[hdr.count as usize * OBJREC_SIZE..].to_vec();
    Ok((hdr, recs, ext, stored))
}

// ---- Record payload builders/parsers -------------------------------------------------

fn push_key(out: &mut Vec<u8>, key: &[u8; 36]) {
    out.extend_from_slice(key);
}

pub fn payload_tomb(key: &[u8; 36], gen: u32, reason: u8) -> Vec<u8> {
    let mut p = Vec::with_capacity(41);
    push_key(&mut p, key);
    p.extend_from_slice(&gen.to_le_bytes());
    p.push(reason);
    p
}

pub fn payload_del_intent(batch: u64, items: &[([u8; 36], u32)]) -> Result<Vec<u8>, String> {
    if items.len() > 1000 {
        return Err("DEL_INTENT exceeds 1000 keys".into());
    }
    let mut p = Vec::with_capacity(10 + items.len() * 40);
    p.extend_from_slice(&batch.to_le_bytes());
    p.extend_from_slice(&(items.len() as u16).to_le_bytes());
    for (k, g) in items {
        push_key(&mut p, k);
        p.extend_from_slice(&g.to_le_bytes());
    }
    Ok(p)
}

pub fn payload_purge(batch: u64, items: &[([u8; 36], u32, u8)]) -> Result<Vec<u8>, String> {
    if items.len() > 1000 {
        return Err("PURGE exceeds 1000 keys".into());
    }
    let mut p = Vec::with_capacity(10 + items.len() * 41);
    p.extend_from_slice(&batch.to_le_bytes());
    p.extend_from_slice(&(items.len() as u16).to_le_bytes());
    for (k, g, st) in items {
        push_key(&mut p, k);
        p.extend_from_slice(&g.to_le_bytes());
        p.push(*st);
    }
    Ok(p)
}

pub fn payload_heat(items: &[([u8; 36], u32)]) -> Result<Vec<u8>, String> {
    if items.len() > 1000 {
        return Err("HEAT exceeds 1000 keys".into());
    }
    let mut p = Vec::with_capacity(2 + items.len() * 40);
    p.extend_from_slice(&(items.len() as u16).to_le_bytes());
    for (k, t) in items {
        push_key(&mut p, k);
        p.extend_from_slice(&t.to_le_bytes());
    }
    Ok(p)
}

pub fn payload_seg_new(seg_ref: u32, name: &str, rows: u16, bytes: u32) -> Vec<u8> {
    let mut p = Vec::new();
    p.extend_from_slice(&seg_ref.to_le_bytes());
    p.extend_from_slice(&(name.len() as u16).to_le_bytes());
    p.extend_from_slice(name.as_bytes());
    p.extend_from_slice(&rows.to_le_bytes());
    p.extend_from_slice(&bytes.to_le_bytes());
    p
}

pub fn payload_place(key: &[u8; 36], seg_ref: u32, seg_row: u16) -> Vec<u8> {
    let mut p = Vec::with_capacity(42);
    push_key(&mut p, key);
    p.extend_from_slice(&seg_ref.to_le_bytes());
    p.extend_from_slice(&seg_row.to_le_bytes());
    p
}

#[cfg(test)]
#[path = "../tests/persist2_codec.rs"]
mod tests;
