//! v2 on-disk formats: ObjRec (128 B), MANIFEST and key helpers (§3.2 (4)).

use std::sync::Arc;

use kvs3_common::s3::{CallOpts, CondPut, ObjectStore};
use serde::{Deserialize, Serialize};

pub const OBJREC_SIZE: usize = 128;
pub const MANIFEST_MAX_BYTES: usize = 64 * 1024;
pub const HISTORY_MAX: usize = 16;

pub const STATE_PRESENT: u8 = 1;
pub const STATE_TOMB: u8 = 2;
pub const STATE_DELETING: u8 = 3;
pub const STATE_GHOST: u8 = 4;

pub const FLAG_MAC_EXT: u8 = 1 << 0;
pub const FLAG_SEG_REF: u8 = 1 << 1;
pub const FLAG_UNREVIVABLE: u8 = 1 << 2;
pub const FLAG_RECHECK: u8 = 1 << 3;

pub const TOMB_LRU: u8 = 1;
pub const TOMB_TTL: u8 = 2;
pub const TOMB_MISSING: u8 = 3;
pub const TOMB_CORRUPT: u8 = 4;
pub const TOMB_ORPHAN: u8 = 5;
pub const TOMB_ADMIN: u8 = 6;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjRec {
    pub key: [u8; 36],
    pub parent: [u8; 36],
    pub pos: u32,
    pub len: u32,
    pub xxh3: u64,
    pub t_store_ms: u64,
    pub t_access_s: u32,
    pub gen: u32,
    pub mod_seq: u64,
    pub state: u8,
    pub class: u8,
    pub durability: u8,
    pub flags: u8,
    pub tomb_at_s: u32,
    pub seg_ref: u32,
    pub seg_row: u16,
    /// Extension fields carried in the checkpoint ext area (not in the 128 B
    /// base record): full segment name, u32 row offset and per-chunk MAC.
    pub ext_seg: String,
    pub ext_seg_off: u32,
    pub ext_mac: String,
}

impl Default for ObjRec {
    fn default() -> Self {
        Self {
            key: [0u8; 36],
            parent: [0u8; 36],
            pos: 0,
            len: 0,
            xxh3: 0,
            t_store_ms: 0,
            t_access_s: 0,
            gen: 0,
            mod_seq: 0,
            state: 0,
            class: 0,
            durability: 0,
            flags: 0,
            tomb_at_s: 0,
            seg_ref: 0,
            seg_row: 0,
            ext_seg: String::new(),
            ext_seg_off: 0,
            ext_mac: String::new(),
        }
    }
}

impl ObjRec {
    pub fn encode(&self) -> [u8; OBJREC_SIZE] {
        let mut b = [0u8; OBJREC_SIZE];
        b[0..36].copy_from_slice(&self.key);
        b[36..72].copy_from_slice(&self.parent);
        b[72..76].copy_from_slice(&self.pos.to_le_bytes());
        b[76..80].copy_from_slice(&self.len.to_le_bytes());
        b[80..88].copy_from_slice(&self.xxh3.to_le_bytes());
        b[88..96].copy_from_slice(&self.t_store_ms.to_le_bytes());
        b[96..100].copy_from_slice(&self.t_access_s.to_le_bytes());
        b[100..104].copy_from_slice(&self.gen.to_le_bytes());
        b[104..112].copy_from_slice(&self.mod_seq.to_le_bytes());
        b[112] = self.state;
        b[113] = self.class;
        b[114] = self.durability;
        b[115] = self.flags;
        b[116..120].copy_from_slice(&self.tomb_at_s.to_le_bytes());
        b[120..124].copy_from_slice(&self.seg_ref.to_le_bytes());
        b[124..126].copy_from_slice(&self.seg_row.to_le_bytes());
        b
    }

    pub fn decode(b: &[u8]) -> Result<Self, String> {
        if b.len() < OBJREC_SIZE {
            return Err(format!("ObjRec truncated: {} bytes", b.len()));
        }
        let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let u64_at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
        let u16_at = |o: usize| u16::from_le_bytes(b[o..o + 2].try_into().unwrap());
        let mut key = [0u8; 36];
        key.copy_from_slice(&b[0..36]);
        let mut parent = [0u8; 36];
        parent.copy_from_slice(&b[36..72]);
        Ok(Self {
            key,
            parent,
            pos: u32_at(72),
            len: u32_at(76),
            xxh3: u64_at(80),
            t_store_ms: u64_at(88),
            t_access_s: u32_at(96),
            gen: u32_at(100),
            mod_seq: u64_at(104),
            state: b[112],
            class: b[113],
            durability: b[114],
            flags: b[115],
            tomb_at_s: u32_at(116),
            seg_ref: u32_at(120),
            seg_row: u16_at(124),
            ext_seg: String::new(),
            ext_seg_off: 0,
            ext_mac: String::new(),
        })
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct HistoryEntry {
    pub t: u64,
    pub f: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ShardRec {
    pub e: u64,
    pub s: u64,
    pub n: u64,
    pub l: u64,
    pub c: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct MeterRec {
    pub used: f64,
    pub total: f64,
    pub accounted: f64,
    pub at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Manifest {
    pub format: u16,
    pub min_reader: u16,
    pub features: Vec<String>,
    pub role: String,
    pub life: String,
    pub frozen_at_ms: u64,
    pub truncated: bool,
    pub bucket: String,
    pub ns: String,
    pub row_bytes: u64,
    pub writer_epoch: u64,
    pub timeline: u64,
    pub fork_seq: u64,
    pub history: Vec<HistoryEntry>,
    pub generation: u64,
    pub wal_floor: u64,
    pub descriptor: serde_json::Value,
    /// Sequence of the last applied DESCRIPTOR WAL record (idempotency gate).
    #[serde(default)]
    pub descriptor_seq: u64,
    pub shards: Vec<ShardRec>,
    pub prev: Vec<u64>,
    pub written_at_ms: u64,
    pub meter: Option<MeterRec>,
}

impl Default for Manifest {
    fn default() -> Self {
        Self {
            format: 2,
            min_reader: 1,
            features: Vec::new(),
            role: "primary".into(),
            life: "active".into(),
            frozen_at_ms: 0,
            truncated: false,
            bucket: String::new(),
            ns: String::new(),
            row_bytes: 0,
            writer_epoch: 0,
            timeline: 0,
            fork_seq: 0,
            history: Vec::new(),
            generation: 0,
            wal_floor: 0,
            descriptor: serde_json::Value::Null,
            descriptor_seq: 0,
            shards: Vec::new(),
            prev: Vec::new(),
            written_at_ms: 0,
            meter: None,
        }
    }
}

impl Manifest {
    pub fn validate(&self) -> Result<(), String> {
        if self.format != 2 {
            return Err(format!("unsupported MANIFEST format {}", self.format));
        }
        if self.min_reader > 1 {
            return Err(format!(
                "MANIFEST min_reader {} is newer than supported 1",
                self.min_reader
            ));
        }
        if !self.features.is_empty() {
            return Err(format!("MANIFEST has unknown features {:?}", self.features));
        }
        if self.bucket.is_empty() || self.ns.is_empty() {
            return Err("MANIFEST missing bucket/ns".into());
        }
        if !matches!(self.role.as_str(), "primary" | "shadow") {
            return Err(format!("MANIFEST invalid role {}", self.role));
        }
        if !matches!(
            self.life.as_str(),
            "active" | "frozen" | "purging" | "orphan"
        ) {
            return Err(format!("MANIFEST invalid life {}", self.life));
        }
        if self.shards.len() != 256 {
            return Err(format!(
                "MANIFEST shards length {} != 256",
                self.shards.len()
            ));
        }
        if self.history.len() > HISTORY_MAX {
            return Err(format!(
                "MANIFEST history length {} > {HISTORY_MAX}",
                self.history.len()
            ));
        }
        if self.prev.len() > 4 {
            return Err(format!("MANIFEST prev length {} > 4", self.prev.len()));
        }
        let bytes = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        if bytes.len() > MANIFEST_MAX_BYTES {
            return Err(format!("MANIFEST exceeds {MANIFEST_MAX_BYTES} bytes"));
        }
        Ok(())
    }

    pub fn with_writer(&self, epoch: u64) -> Self {
        let mut m = self.clone();
        if m.timeline != epoch {
            m.history.push(HistoryEntry {
                t: epoch,
                f: m.fork_seq,
            });
            if m.history.len() > 16 {
                let drop_n = m.history.len() - 16;
                m.history.drain(0..drop_n);
            }
            m.timeline = epoch;
        }
        m.writer_epoch = epoch;
        m.generation = m.generation.saturating_add(1);
        m
    }

    pub fn history_pairs(&self) -> Vec<(u64, u64)> {
        self.history.iter().map(|h| (h.t, h.f)).collect()
    }
}

pub fn manifest_prefix(meta_bucket: &str, bucket: &str, ns: &str) -> String {
    let _ = meta_bucket;
    format!("kvcat-meta/{bucket}/{ns}/v2")
}

pub fn manifest_key(meta_bucket: &str, bucket: &str, ns: &str) -> String {
    format!("{}/MANIFEST", manifest_prefix(meta_bucket, bucket, ns))
}

pub fn manifest_copy_key(meta_bucket: &str, bucket: &str, ns: &str, generation: u64) -> String {
    format!(
        "{}/manifest/{:016x}.json",
        manifest_prefix(meta_bucket, bucket, ns),
        generation
    )
}

pub fn checkpoint_key(
    meta_bucket: &str,
    bucket: &str,
    ns: &str,
    shard: u8,
    writer_epoch: u64,
    base_seq: u64,
) -> String {
    format!(
        "{}/ckpt/{:02x}/{:016x}-{:016x}.kc",
        manifest_prefix(meta_bucket, bucket, ns),
        shard,
        writer_epoch,
        base_seq
    )
}

pub fn wal2_key(meta_bucket: &str, bucket: &str, ns: &str, wal_id: u64) -> String {
    format!(
        "{}/wal/{:016x}.kw",
        manifest_prefix(meta_bucket, bucket, ns),
        wal_id
    )
}

pub fn snap_latest_key(meta_bucket: &str, bucket: &str, ns: &str) -> String {
    format!("{}/snap-latest", manifest_prefix(meta_bucket, bucket, ns))
}

pub async fn load_manifest(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    bucket: &str,
    ns: &str,
) -> Result<Option<(Manifest, String)>, String> {
    let key = manifest_key(meta_bucket, bucket, ns);
    let resp = store
        .get(meta_bucket, &key)
        .await
        .map_err(|e| e.to_string())?;
    if resp.status == 404 {
        return Ok(None);
    }
    if resp.status != 200 {
        return Err(format!("MANIFEST get status {}", resp.status));
    }
    let m: Manifest = serde_json::from_slice(&resp.body).map_err(|e| e.to_string())?;
    m.validate()?;
    if m.bucket != bucket || m.ns != ns {
        return Err(format!(
            "MANIFEST identity mismatch: {}/{} != {}/{}",
            m.bucket, m.ns, bucket, ns
        ));
    }
    let etag = resp.header("etag").unwrap_or("").to_string();
    Ok(Some((m, etag)))
}

pub async fn store_manifest(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    bucket: &str,
    ns: &str,
    m: &Manifest,
    if_match: Option<&str>,
) -> Result<CondPut, String> {
    m.validate()?;
    let key = manifest_key(meta_bucket, bucket, ns);
    let body = serde_json::to_vec(m).map_err(|e| e.to_string())?;
    let meta = std::collections::BTreeMap::new();
    let opts = CallOpts {
        timeout: Some(std::time::Duration::from_secs(10)),
        ..CallOpts::default()
    };
    match if_match {
        Some(e) => store
            .put_if_match(meta_bucket, &key, &body, &meta, e, &opts)
            .await
            .map_err(|e| e.to_string()),
        None => store
            .put_if_absent(meta_bucket, &key, &body, &meta, &opts)
            .await
            .map_err(|e| e.to_string()),
    }
}

#[cfg(test)]
#[path = "../tests/persist2_format.rs"]
mod tests;
