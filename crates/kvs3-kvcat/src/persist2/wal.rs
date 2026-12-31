//! v2 WAL header/record codecs and group-commit limits (CP-10).

pub const WAL_FLUSH_INTERVAL_MS: u64 = 1_000;
pub const WAL_FLUSH_BYTES: usize = 4 * 1024 * 1024;

pub const REC_PUT: u8 = 1;
pub const REC_TOMB: u8 = 2;
pub const REC_DEL_INTENT: u8 = 3;
pub const REC_PURGE: u8 = 4;
pub const REC_PLACE: u8 = 5;
pub const REC_HEAT: u8 = 6;
pub const REC_DESCRIPTOR: u8 = 7;
pub const REC_RESET: u8 = 9;
pub const REC_SEG_NEW: u8 = 10;
pub const REC_FENCE: u8 = 11;

/// Known WAL record kinds (type 8 is intentionally reserved/unknown).
pub fn is_known_kind(kind: u8) -> bool {
    matches!(
        kind,
        REC_PUT
            | REC_TOMB
            | REC_DEL_INTENT
            | REC_PURGE
            | REC_PLACE
            | REC_HEAT
            | REC_DESCRIPTOR
            | REC_RESET
            | REC_SEG_NEW
            | REC_FENCE
    )
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WalHeader {
    pub format: u16,
    pub min_reader: u16,
    pub features: u32,
    pub writer_epoch: u64,
    pub wal_id: u64,
    pub first_seq: u64,
    pub last_seq: u64,
    pub nonce: u64,
    pub prev_crc: u32,
    pub records: u32,
}

impl WalHeader {
    pub fn encode(&self) -> [u8; 64] {
        let mut h = [0u8; 64];
        h[..8].copy_from_slice(b"KVS3WAL2");
        h[8..10].copy_from_slice(&self.format.to_le_bytes());
        h[10..12].copy_from_slice(&self.min_reader.to_le_bytes());
        h[12..16].copy_from_slice(&self.features.to_le_bytes());
        h[16..24].copy_from_slice(&self.writer_epoch.to_le_bytes());
        h[24..32].copy_from_slice(&self.wal_id.to_le_bytes());
        h[32..40].copy_from_slice(&self.first_seq.to_le_bytes());
        h[40..48].copy_from_slice(&self.last_seq.to_le_bytes());
        h[48..56].copy_from_slice(&self.nonce.to_le_bytes());
        h[56..60].copy_from_slice(&self.prev_crc.to_le_bytes());
        h[60..64].copy_from_slice(&self.records.to_le_bytes());
        h
    }

    pub fn decode(h: &[u8]) -> Result<Self, String> {
        if h.len() < 64 || &h[..8] != b"KVS3WAL2" {
            return Err("bad WAL header".into());
        }
        let u16_at = |o: usize| u16::from_le_bytes(h[o..o + 2].try_into().unwrap());
        let u32_at = |o: usize| u32::from_le_bytes(h[o..o + 4].try_into().unwrap());
        let u64_at = |o: usize| u64::from_le_bytes(h[o..o + 8].try_into().unwrap());
        Ok(Self {
            format: u16_at(8),
            min_reader: u16_at(10),
            features: u32_at(12),
            writer_epoch: u64_at(16),
            wal_id: u64_at(24),
            first_seq: u64_at(32),
            last_seq: u64_at(40),
            nonce: u64_at(48),
            prev_crc: u32_at(56),
            records: u32_at(60),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WalRecord {
    pub kind: u8,
    pub flags: u8,
    pub seq: u64,
    pub at_ms: u64,
    pub payload: Vec<u8>,
}

impl WalRecord {
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        if self.payload.len() > u16::MAX as usize {
            return Err("WAL record payload exceeds u16".into());
        }
        let mut out = Vec::with_capacity(22 + self.payload.len());
        out.push(self.kind);
        out.push(self.flags);
        out.extend_from_slice(&(self.payload.len() as u16).to_le_bytes());
        out.extend_from_slice(&self.seq.to_le_bytes());
        out.extend_from_slice(&self.at_ms.to_le_bytes());
        out.extend_from_slice(&self.payload);
        Ok(out)
    }

    pub fn decode(b: &[u8]) -> Result<(Self, usize), String> {
        if b.len() < 20 {
            return Err("WAL record truncated".into());
        }
        let len = u16::from_le_bytes([b[2], b[3]]) as usize;
        if b.len() < 20 + len {
            return Err("WAL record payload truncated".into());
        }
        if !is_known_kind(b[0]) {
            return Err(format!("unknown WAL record kind {}", b[0]));
        }
        let seq = u64::from_le_bytes(b[4..12].try_into().unwrap());
        let at_ms = u64::from_le_bytes(b[12..20].try_into().unwrap());
        let payload = b[20..20 + len].to_vec();
        let used = 20 + len;
        Ok((
            Self {
                kind: b[0],
                flags: b[1],
                seq,
                at_ms,
                payload,
            },
            used,
        ))
    }
}

/// True when a pending WAL buffer should flush (group commit <=1 s / 4 MiB).
pub fn should_flush(bytes: usize, elapsed_ms: u64) -> bool {
    bytes >= WAL_FLUSH_BYTES || elapsed_ms >= WAL_FLUSH_INTERVAL_MS
}

/// Shard index for a raw 36-byte key (first byte).
pub fn shard_for_key(key: &[u8; 36]) -> u8 {
    key[0]
}

#[cfg(test)]
#[path = "../tests/persist2_wal.rs"]
mod tests;
