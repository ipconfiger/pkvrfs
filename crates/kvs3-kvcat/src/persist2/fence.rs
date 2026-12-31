//! FENCE records, history timeline and safe_seq (AV-04).

pub use crate::fence::{safe_seq, TAKEOVER_QUARANTINE_MS, WAL_RETENTION_MS};

pub const FENCE_TYPE: u8 = 11;
pub const FENCE_SEGMENT_MAGIC: &[u8; 8] = b"KVS3WAL2";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FenceRecord {
    pub seq: u64,
    pub at_ms: u64,
    pub writer_epoch: u64,
    pub nonce: u64,
    pub holder: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FenceDecodeError {
    Truncated,
    BadType,
    BadFlags,
    BadLength,
    BadUtf8,
}

/// Encode a FENCE WAL record (type 11, flags 0) exactly as §3.2 (4)/AV-04:
/// `type:u8, flags:u8, len:u16, seq:u64, at_ms:u64, writer_epoch:u64,
/// nonce:u64, holder utf8 (<=256 B)`.
pub fn encode_fence_record(r: &FenceRecord) -> Result<Vec<u8>, String> {
    let holder = r.holder.as_bytes();
    if holder.len() > 256 {
        return Err("fence holder exceeds 256 bytes".into());
    }
    let mut payload = Vec::with_capacity(16 + holder.len());
    payload.extend_from_slice(&r.writer_epoch.to_le_bytes());
    payload.extend_from_slice(&r.nonce.to_le_bytes());
    payload.extend_from_slice(holder);
    super::wal::WalRecord {
        kind: FENCE_TYPE,
        flags: 0,
        seq: r.seq,
        at_ms: r.at_ms,
        payload,
    }
    .encode()
}

pub fn decode_fence_record(bytes: &[u8]) -> Result<FenceRecord, FenceDecodeError> {
    let (rec, used) = super::wal::WalRecord::decode(bytes).map_err(|e| {
        if e.contains("truncated") {
            FenceDecodeError::Truncated
        } else if e.contains("kind") {
            FenceDecodeError::BadType
        } else {
            FenceDecodeError::BadLength
        }
    })?;
    if rec.kind != FENCE_TYPE {
        return Err(FenceDecodeError::BadType);
    }
    if rec.flags != 0 {
        return Err(FenceDecodeError::BadFlags);
    }
    if used != bytes.len() || rec.payload.len() < 16 {
        return Err(FenceDecodeError::BadLength);
    }
    let writer_epoch = u64::from_le_bytes(rec.payload[0..8].try_into().unwrap());
    let nonce = u64::from_le_bytes(rec.payload[8..16].try_into().unwrap());
    let holder =
        String::from_utf8(rec.payload[16..].to_vec()).map_err(|_| FenceDecodeError::BadUtf8)?;
    Ok(FenceRecord {
        seq: rec.seq,
        at_ms: rec.at_ms,
        writer_epoch,
        nonce,
        holder,
    })
}

/// Encode the 64-byte v2 WAL segment header (§3.2 (4)).
pub fn encode_wal_header(
    writer_epoch: u64,
    wal_id: u64,
    first_seq: u64,
    last_seq: u64,
    nonce: u64,
    prev_crc: u32,
    records: u32,
) -> [u8; 64] {
    let mut h = [0u8; 64];
    h[..8].copy_from_slice(FENCE_SEGMENT_MAGIC);
    h[8..10].copy_from_slice(&1u16.to_le_bytes()); // format=1
    h[10..12].copy_from_slice(&1u16.to_le_bytes()); // min_reader=1
    h[12..16].copy_from_slice(&0u32.to_le_bytes()); // features
    h[16..24].copy_from_slice(&writer_epoch.to_le_bytes());
    h[24..32].copy_from_slice(&wal_id.to_le_bytes());
    h[32..40].copy_from_slice(&first_seq.to_le_bytes());
    h[40..48].copy_from_slice(&last_seq.to_le_bytes());
    h[48..56].copy_from_slice(&nonce.to_le_bytes());
    h[56..60].copy_from_slice(&prev_crc.to_le_bytes());
    h[60..64].copy_from_slice(&records.to_le_bytes());
    h
}

#[cfg(test)]
#[path = "../tests/persist2_fence.rs"]
mod tests;

/// Append a FENCE record for a new writer epoch and commit the MANIFEST
/// (AV-04). Returns the new writer_epoch/timeline.
pub async fn fence_ns(
    rt: &mut super::runtime::V2Runtime,
    holder: &str,
    at_ms: u64,
) -> Result<u64, String> {
    let new_epoch = rt
        .manifest
        .writer_epoch
        .max(rt.manifest.timeline)
        .saturating_add(1)
        .max(1);
    let mut payload = Vec::with_capacity(16 + holder.len().min(256));
    payload.extend_from_slice(&new_epoch.to_le_bytes());
    payload.extend_from_slice(&rt.nonce.to_le_bytes());
    payload.extend_from_slice(&holder.as_bytes()[..holder.len().min(256)]);
    let rec = super::wal::WalRecord {
        kind: super::wal::REC_FENCE,
        flags: 0,
        seq: rt.manifest.fork_seq,
        at_ms,
        payload,
    };
    // Update the epoch/timeline/history before appending so the FENCE segment
    // header carries the new writer_epoch, then CAS the MANIFEST.
    rt.manifest.writer_epoch = new_epoch;
    rt.manifest.timeline = new_epoch;
    if !rt.manifest.history.iter().any(|h| h.t == new_epoch) {
        rt.manifest.history.push(super::format::HistoryEntry {
            t: new_epoch,
            f: rt.manifest.fork_seq,
        });
        if rt.manifest.history.len() > super::format::HISTORY_MAX {
            let d = rt.manifest.history.len() - super::format::HISTORY_MAX;
            rt.manifest.history.drain(0..d);
        }
    }
    rt.commit_manifest(at_ms).await?;
    rt.append_wal(&[rec], at_ms).await?;
    Ok(new_epoch)
}
