use sha2::{Digest, Sha256};
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum KeyError {
    #[error("invalid key id: {0}")]
    InvalidKeyId(String),
    #[error("invalid object key: {0}")]
    InvalidObjectKey(String),
    #[error("block hash too short: {0} bytes")]
    ShortHash(usize),
    #[error("invalid group index: {0}")]
    InvalidGroup(String),
    #[error("invalid hex: {0}")]
    Hex(String),
    #[error("object key violates RustFS naming rules: {0}")]
    NamingRule(String),
    #[error("output buffer too small: need {0} bytes")]
    BufferTooSmall(usize),
}

/// First 16 hex chars of SHA-256(instance_id): the short instance id used in
/// probe keys, segment keys, and trace headers (§3.5).
pub fn inst16(instance_id: &str) -> String {
    let d = Sha256::digest(instance_id.as_bytes());
    hex::encode(&d[..8])
}

/// OffloadKey is a block hash followed by a big-endian u32 group index.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct OffloadKey {
    pub block_hash: Vec<u8>,
    pub group_idx: u32,
}

impl OffloadKey {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, KeyError> {
        if bytes.len() < 4 {
            return Err(KeyError::InvalidKeyId(format!(
                "too short: {}",
                bytes.len()
            )));
        }
        let (hash, group) = bytes.split_at(bytes.len() - 4);
        if hash.is_empty() {
            return Err(KeyError::ShortHash(0));
        }
        let group_idx = u32::from_be_bytes([group[0], group[1], group[2], group[3]]);
        Ok(Self {
            block_hash: hash.to_vec(),
            group_idx,
        })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = self.block_hash.clone();
        out.extend_from_slice(&self.group_idx.to_be_bytes());
        out
    }
}

/// Key id used in the kvcat protocol and metadata: <hash-hex>-g<group>.
pub fn key_id(block_hash: &[u8], group_idx: u32) -> Result<String, KeyError> {
    if block_hash.is_empty() {
        return Err(KeyError::ShortHash(0));
    }
    Ok(format!("{}-g{}", hex::encode(block_hash), group_idx))
}

pub fn key_id_from_offload(key: &[u8]) -> Result<String, KeyError> {
    let k = OffloadKey::from_bytes(key)?;
    key_id(&k.block_hash, k.group_idx)
}

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

/// Format <hash-hex>-g<group> directly into a caller-provided buffer without
/// any intermediate allocation. Returns the number of bytes written.
pub fn key_id_into(block_hash: &[u8], group_idx: u32, out: &mut [u8]) -> Result<usize, KeyError> {
    if block_hash.is_empty() {
        return Err(KeyError::ShortHash(0));
    }
    let mut digits = [0u8; 10];
    let mut nd = 0usize;
    let mut g = group_idx;
    loop {
        digits[nd] = b'0' + (g % 10) as u8;
        nd += 1;
        g /= 10;
        if g == 0 {
            break;
        }
    }
    let needed = block_hash.len() * 2 + 2 + nd;
    if out.len() < needed {
        return Err(KeyError::BufferTooSmall(needed));
    }
    let mut w = 0usize;
    for &b in block_hash {
        out[w] = HEX_LOWER[(b >> 4) as usize];
        out[w + 1] = HEX_LOWER[(b & 0x0f) as usize];
        w += 2;
    }
    out[w] = b'-';
    out[w + 1] = b'g';
    w += 2;
    for i in 0..nd {
        out[w + i] = digits[nd - 1 - i];
    }
    Ok(needed)
}

/// Zero-extra-allocation variant of key_id_from_offload: parses the offload
/// key in place and writes its key id into `out`.
pub fn key_id_from_offload_into(key: &[u8], out: &mut [u8]) -> Result<usize, KeyError> {
    if key.len() < 4 {
        return Err(KeyError::InvalidKeyId(format!("too short: {}", key.len())));
    }
    let (hash, group) = key.split_at(key.len() - 4);
    if hash.is_empty() {
        return Err(KeyError::ShortHash(0));
    }
    let group_idx = u32::from_be_bytes([group[0], group[1], group[2], group[3]]);
    key_id_into(hash, group_idx, out)
}

/// SE-02 canonical key id: exactly 64 lowercase hex characters, `-g`, and a
/// canonical decimal u32 group index (no leading zeros except `0`).
pub fn parse_key_id(k: &str) -> Result<OffloadKey, KeyError> {
    let idx = k
        .rfind("-g")
        .ok_or_else(|| KeyError::InvalidKeyId(k.to_string()))?;
    let (hex_part, group_part) = k.split_at(idx);
    let group_str = &group_part[2..];
    if hex_part.is_empty() {
        return Err(KeyError::InvalidKeyId(k.to_string()));
    }
    if !hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(KeyError::Hex(k.to_string()));
    }
    if hex_part.len() != 64
        || !hex_part
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(KeyError::InvalidKeyId(k.to_string()));
    }
    if group_str.is_empty()
        || !group_str.bytes().all(|b| b.is_ascii_digit())
        || (group_str.len() > 1 && group_str.starts_with('0'))
    {
        return Err(KeyError::InvalidGroup(group_str.to_string()));
    }
    let block_hash = hex::decode(hex_part).map_err(|e| KeyError::Hex(e.to_string()))?;
    let group_idx: u32 = group_str
        .parse()
        .map_err(|_| KeyError::InvalidGroup(group_str.to_string()))?;
    Ok(OffloadKey {
        block_hash,
        group_idx,
    })
}

/// Strong 36-byte canonical key id (32-byte block hash + big-endian u32
/// group index), used by SE-02 validation boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct KeyId(pub [u8; 36]);

impl KeyId {
    pub const NONE: KeyId = KeyId([0u8; 36]);

    pub fn parse_kid(s: &str) -> Result<Self, KeyError> {
        let ok = parse_key_id(s)?;
        let mut out = [0u8; 36];
        out[..32].copy_from_slice(&ok.block_hash);
        out[32..].copy_from_slice(&ok.group_idx.to_be_bytes());
        Ok(Self(out))
    }

    /// Offload keys are exactly 36 bytes; reject shorter/legacy keys.
    pub fn from_offload(b: &[u8]) -> Result<Self, KeyError> {
        if b.len() != 36 {
            return Err(KeyError::InvalidKeyId(format!(
                "offload key must be 36 bytes, got {}",
                b.len()
            )));
        }
        let mut out = [0u8; 36];
        out.copy_from_slice(b);
        Ok(Self(out))
    }

    pub fn as_bytes(&self) -> &[u8; 36] {
        &self.0
    }

    pub fn to_kid(&self) -> String {
        let group = u32::from_be_bytes(self.0[32..36].try_into().unwrap());
        format!("{}-g{group}", hex::encode(&self.0[..32]))
    }
}

/// Strong 8-byte namespace id (16 lowercase hex characters).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NsId(pub [u8; 8]);

impl NsId {
    pub fn parse(s: &str) -> Result<Self, KeyError> {
        if s.len() != 16
            || !s
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(KeyError::InvalidKeyId(format!("invalid ns id: {s}")));
        }
        let raw = hex::decode(s).map_err(|e| KeyError::Hex(e.to_string()))?;
        let mut out = [0u8; 8];
        out.copy_from_slice(&raw);
        Ok(Self(out))
    }

    pub fn as_bytes(&self) -> &[u8; 8] {
        &self.0
    }

    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }
}

/// Object key: kv/<ns_id>/<hex[0..2]>/<hex[2..4]>/<hex>-g<group>.kv
/// Authorized probe object key for an instance (keyspace family `probe`).
pub fn probe_key(instance_id: &str) -> String {
    format!("kv/_kvs3_probe/{}", inst16(instance_id))
}

/// Namespace descriptor object key (keyspace family `ns-descriptor`).
pub fn snap_key(ns_id: &str) -> Result<String, KeyError> {
    if ns_id.is_empty()
        || ns_id.starts_with('/')
        || ns_id.ends_with('/')
        || ns_id.contains("//")
        || ns_id.contains('\0')
    {
        return Err(KeyError::NamingRule(format!("_ns/{ns_id}.json")));
    }
    Ok(format!("_ns/{ns_id}.json"))
}

/// Classify an object key against the EN-25 keyspace families (the registry
/// in `ci/keyspace.toml` names these ids; keep in sync).
pub fn describe_key(object: &str) -> Option<&'static str> {
    if object.starts_with("kv/_kvs3_probe/") {
        return Some("probe");
    }
    if object.starts_with("seg2/") {
        return Some("seg2");
    }
    if object.starts_with("seg/") {
        return Some("seg-v1");
    }
    if object.starts_with("_ns/") && object.ends_with(".json") {
        return Some("ns-descriptor");
    }
    if object.starts_with("kv/") {
        return Some("row");
    }
    // Registry family `_epoch/{bucket}.json` lives at the meta bucket root,
    // not under the kvcat-meta/ key prefix (C076).
    if let Some(rest) = object.strip_prefix("_epoch/") {
        if rest.ends_with(".json") && rest.len() > 5 && !rest.contains('/') {
            return Some("epoch");
        }
    }
    if object == "kvcat-meta/_epoch.json" {
        return Some("epoch-legacy");
    }
    if object.starts_with("kvcat-meta/") {
        // v1-frozen keys carry a state-latest.zst suffix too, so classify the
        // family before the generic state/snap suffix arms (C076).
        if object.contains("/v1-frozen/") {
            return Some("v1-frozen");
        }
        if object.ends_with("/v2/snap-latest") {
            return Some("meta-v2-snap");
        }
        if object.ends_with("/v2/state-latest.zst") {
            return Some("meta-v2-state");
        }
        if object.ends_with("/snap-latest") {
            return Some("meta-snap-v1");
        }
        if object.ends_with("/state-latest.zst") {
            return Some("meta-state-v1");
        }
        if object.contains("/wal/") && object.ends_with(".zst") {
            return Some("meta-wal-v1");
        }
        if object.ends_with("/LEASE") {
            return Some("lease");
        }
        if object.ends_with("/RULES") {
            return Some("rules");
        }
        if object.contains("/_probe/") {
            return Some("meta-probe");
        }
    }
    None
}

pub fn object_key(ns_id: &str, block_hash: &[u8], group_idx: u32) -> Result<String, KeyError> {
    let h = hex::encode(block_hash);
    if h.len() < 4 {
        return Err(KeyError::ShortHash(block_hash.len()));
    }
    let k = format!("{h}-g{group_idx}");
    let key = format!("kv/{ns_id}/{}/{}/{k}.kv", &h[0..2], &h[2..4]);
    validate_object_key(&key)?;
    Ok(key)
}

pub fn object_key_from_offload(ns_id: &str, offload_key: &[u8]) -> Result<String, KeyError> {
    let k = OffloadKey::from_bytes(offload_key)?;
    object_key(ns_id, &k.block_hash, k.group_idx)
}

/// Zero-allocation variant of `object_key_from_offload`: writes
/// `kv/{ns}/{hex[0..2]}/{hex[2..4]}/{hex}-g{group}.kv` directly into `out`.
/// Performs the same validation as the string-producing version.
pub fn object_key_from_offload_into(
    ns_id: &str,
    offload_key: &[u8],
    out: &mut [u8],
) -> Result<usize, KeyError> {
    if offload_key.len() < 4 {
        return Err(KeyError::InvalidKeyId(format!(
            "too short: {}",
            offload_key.len()
        )));
    }
    let (hash, group) = offload_key.split_at(offload_key.len() - 4);
    if hash.is_empty() {
        return Err(KeyError::ShortHash(0));
    }
    if hash.len() < 2 {
        return Err(KeyError::ShortHash(hash.len()));
    }
    let group_idx = u32::from_be_bytes([group[0], group[1], group[2], group[3]]);
    // Naming rule check equivalent to validate_object_key on the final key.
    // The fixed prefix/segments never introduce invalid patterns themselves, so
    // invalid output can only come from ns_id.
    if ns_id.is_empty()
        || ns_id.starts_with('/')
        || ns_id.ends_with('/')
        || ns_id.contains("//")
        || ns_id.contains('\0')
    {
        let h = hex::encode(hash);
        let full = format!("kv/{ns_id}/{}/{}/{}-g{group_idx}.kv", &h[0..2], &h[2..4], h);
        return Err(KeyError::NamingRule(full));
    }
    let mut digits = [0u8; 10];
    let mut nd = 0usize;
    let mut g = group_idx;
    loop {
        digits[nd] = b'0' + (g % 10) as u8;
        nd += 1;
        g /= 10;
        if g == 0 {
            break;
        }
    }
    let needed = 15 + ns_id.len() + hash.len() * 2 + nd;
    if out.len() < needed {
        return Err(KeyError::BufferTooSmall(needed));
    }
    let mut w = 0usize;
    out[w..w + 3].copy_from_slice(b"kv/");
    w += 3;
    out[w..w + ns_id.len()].copy_from_slice(ns_id.as_bytes());
    w += ns_id.len();
    out[w] = b'/';
    w += 1;
    // First two hex chars (high/low nibble of first hash byte).
    out[w] = HEX_LOWER[(hash[0] >> 4) as usize];
    out[w + 1] = HEX_LOWER[(hash[0] & 0x0f) as usize];
    w += 2;
    out[w] = b'/';
    w += 1;
    out[w] = HEX_LOWER[(hash[1] >> 4) as usize];
    out[w + 1] = HEX_LOWER[(hash[1] & 0x0f) as usize];
    w += 2;
    out[w] = b'/';
    w += 1;
    for &b in hash {
        out[w] = HEX_LOWER[(b >> 4) as usize];
        out[w + 1] = HEX_LOWER[(b & 0x0f) as usize];
        w += 2;
    }
    out[w] = b'-';
    out[w + 1] = b'g';
    w += 2;
    for i in 0..nd {
        out[w + i] = digits[nd - 1 - i];
    }
    w += nd;
    out[w..w + 3].copy_from_slice(b".kv");
    w += 3;
    Ok(w)
}

/// Parse an object key back into (ns_id, block_hash, group_idx).
pub fn parse_object_key(object: &str) -> Result<(String, Vec<u8>, u32), KeyError> {
    validate_object_key(object)?;
    let parts: Vec<&str> = object.split('/').collect();
    if parts.len() != 5 || parts[0] != "kv" || !parts[4].ends_with(".kv") {
        return Err(KeyError::InvalidObjectKey(object.to_string()));
    }
    let ns_id = parts[1].to_string();
    let stem = &parts[4][..parts[4].len() - 3];
    let ok = parse_key_id(stem).map_err(|_| KeyError::InvalidObjectKey(object.to_string()))?;
    let hex_hash = hex::encode(&ok.block_hash);
    if hex_hash.len() < 4 {
        return Err(KeyError::InvalidObjectKey(object.to_string()));
    }
    if parts[2] != &hex_hash[0..2] || parts[3] != &hex_hash[2..4] {
        return Err(KeyError::InvalidObjectKey(object.to_string()));
    }
    Ok((ns_id, ok.block_hash, ok.group_idx))
}

/// A key approved for physical deletion. Fields are private and the only
/// constructors are the functions below, so kvcat can never delete a key that
/// does not match the canonical layout (§3.1, CP-01).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletableKey(String);

impl DeletableKey {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for DeletableKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Only canonical row keys of the given namespace: kv/{ns}/{h0h1}/{h2h3}/{hash}-g{group}.kv
pub fn deletable_row_key(ns: &str, object: &str) -> Result<DeletableKey, KeyError> {
    if ns.is_empty() || ns.starts_with('_') {
        return Err(KeyError::InvalidObjectKey(object.to_string()));
    }
    let (got, hash, group) = parse_object_key(object)?;
    if got != ns || hash.len() != 32 {
        return Err(KeyError::InvalidObjectKey(object.to_string()));
    }
    let canon = object_key(ns, &hash, group)?;
    if canon != object {
        return Err(KeyError::InvalidObjectKey(object.to_string()));
    }
    Ok(DeletableKey(canon))
}

/// Metadata keys kvcat owns: state/snapshot/WAL objects under the namespace
/// (plus v2/* and v1-frozen/{ns}/* for later formats).
pub fn deletable_meta_key(bucket: &str, ns: &str, key: &str) -> Result<DeletableKey, KeyError> {
    if bucket.is_empty() || ns.is_empty() || ns.contains('/') || ns.starts_with('_') {
        return Err(KeyError::InvalidObjectKey(key.to_string()));
    }
    let ns_prefix = format!("kvcat-meta/{bucket}/{ns}/");
    let ok = if let Some(rest) = key.strip_prefix(&ns_prefix) {
        rest == "snap-latest"
            || rest == "state-latest.zst"
            || rest == "wal-latest.zst"
            || (rest.starts_with("wal/")
                && rest.len() > 4
                && !rest[4..].contains('/')
                && rest.ends_with(".zst"))
            || (rest.starts_with("v2/") && rest.len() > 3 && !rest.contains(".."))
    } else {
        let frozen = format!("kvcat-meta/{bucket}/v1-frozen/{ns}/");
        key.strip_prefix(&frozen)
            .map(|rest| !rest.is_empty() && !rest.contains(".."))
            .unwrap_or(false)
    };
    if !ok || key.contains("..") || key.contains("//") {
        return Err(KeyError::InvalidObjectKey(key.to_string()));
    }
    Ok(DeletableKey(key.to_string()))
}

/// Canonical packed segment object of the given namespace. Only valid when
/// the legacy segment path is explicitly enabled (segment_v1_unsafe).
pub fn deletable_seg_key(ns: &str, key: &str) -> Result<DeletableKey, KeyError> {
    if ns.is_empty() || ns.starts_with('_') {
        return Err(KeyError::InvalidObjectKey(key.to_string()));
    }
    let p = parse_segment_object_key(key)?;
    if p.ns != ns {
        return Err(KeyError::InvalidObjectKey(key.to_string()));
    }
    // Canonical re-encode equality (CP-01): rejects uppercase shard hex,
    // leading-zero/'+' timestamps or counters and other non-canonical forms.
    let shards = format!("{}{}", p.h01, p.h23);
    let hash = hex::decode(&shards).map_err(|_| KeyError::InvalidObjectKey(key.to_string()))?;
    if hash.len() < 2 {
        return Err(KeyError::InvalidObjectKey(key.to_string()));
    }
    let canon = segment_object_key(&p.ns, &hash, p.ts_ms, &p.inst16, &p.job_id, p.n)?;
    if canon != key {
        return Err(KeyError::InvalidObjectKey(key.to_string()));
    }
    Ok(DeletableKey(canon))
}

/// Self-check probe object: kvcat-meta/{bucket}/_probe/{nonce:016x}.
pub fn deletable_probe_key(bucket: &str, nonce: u64) -> DeletableKey {
    DeletableKey(format!("kvcat-meta/{bucket}/_probe/{nonce:016x}"))
}

/// Prefix for all packed segment objects of a namespace.
pub fn seg_prefix(ns_id: &str) -> String {
    format!("seg/{ns_id}/")
}

/// Parsed segment object key:
/// `seg/{ns}/{h0h1}/{h2h3}/{ms}-{inst16}-{job_id}-{n}.seg`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SegmentKeyParts {
    pub ns: String,
    pub h01: String,
    pub h23: String,
    pub ts_ms: u64,
    pub inst16: String,
    pub job_id: String,
    pub n: u32,
}

/// Build a segment object key in the canonical layout. `block_hash` supplies
/// the two shard directories (`h0h1`/`h2h3`); `ts_ms` is the creation
/// timestamp in milliseconds (also used by reconcile age sweeps).
pub fn segment_object_key(
    ns_id: &str,
    block_hash: &[u8],
    ts_ms: u64,
    inst16: &str,
    job_id: &str,
    n: u32,
) -> Result<String, KeyError> {
    let h = hex::encode(block_hash);
    if h.len() < 4 {
        return Err(KeyError::ShortHash(block_hash.len()));
    }
    if inst16.is_empty()
        || inst16.contains('/')
        || inst16.contains('\0')
        || inst16.contains('-')
        || job_id.is_empty()
        || job_id.contains('/')
        || job_id.contains('\0')
    {
        return Err(KeyError::NamingRule(format!(
            "seg/{ns_id}/{}/{}/{}-{}-{}-{}.seg",
            &h[0..2],
            &h[2..4],
            ts_ms,
            inst16,
            job_id,
            n
        )));
    }
    let key = format!(
        "seg/{ns_id}/{}/{}/{}-{}-{}-{}.seg",
        &h[0..2],
        &h[2..4],
        ts_ms,
        inst16,
        job_id,
        n
    );
    validate_object_key(&key)?;
    Ok(key)
}

/// Parse a segment object key. Unknown/unparseable keys return an error so
/// callers (reconcile sweeps) can conservatively leave them alone.
pub fn parse_segment_object_key(key: &str) -> Result<SegmentKeyParts, KeyError> {
    validate_object_key(key)?;
    let parts: Vec<&str> = key.split('/').collect();
    if parts.len() != 5 || parts[0] != "seg" {
        return Err(KeyError::InvalidObjectKey(key.to_string()));
    }
    let ns = parts[1];
    let h01 = parts[2];
    let h23 = parts[3];
    if ns.is_empty()
        || h01.len() != 2
        || h23.len() != 2
        || !h01.bytes().all(|b| b.is_ascii_hexdigit())
        || !h23.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(KeyError::InvalidObjectKey(key.to_string()));
    }
    let stem = parts[4]
        .strip_suffix(".seg")
        .ok_or_else(|| KeyError::InvalidObjectKey(key.to_string()))?;
    let seg_parts: Vec<&str> = stem.split('-').collect();
    if seg_parts.len() < 4 {
        return Err(KeyError::InvalidObjectKey(key.to_string()));
    }
    let ts_ms: u64 = seg_parts[0]
        .parse()
        .map_err(|_| KeyError::InvalidObjectKey(key.to_string()))?;
    let inst16 = seg_parts[1];
    let n: u32 = seg_parts[seg_parts.len() - 1]
        .parse()
        .map_err(|_| KeyError::InvalidObjectKey(key.to_string()))?;
    let job_id = seg_parts[2..seg_parts.len() - 1].join("-");
    if inst16.is_empty() || job_id.is_empty() {
        return Err(KeyError::InvalidObjectKey(key.to_string()));
    }
    Ok(SegmentKeyParts {
        ns: ns.to_string(),
        h01: h01.to_string(),
        h23: h23.to_string(),
        ts_ms,
        inst16: inst16.to_string(),
        job_id,
        n,
    })
}

pub fn validate_object_key(key: &str) -> Result<(), KeyError> {
    if key.is_empty() || key.starts_with('/') || key.contains("//") {
        return Err(KeyError::NamingRule(key.to_string()));
    }
    if key.contains('\0') {
        return Err(KeyError::NamingRule(key.to_string()));
    }
    Ok(())
}

pub fn validate_key_id(k: &str) -> Result<(), KeyError> {
    if k.is_empty() || k.starts_with('/') || k.contains("//") {
        return Err(KeyError::NamingRule(k.to_string()));
    }
    let ok = parse_key_id(k)?;
    if key_id(&ok.block_hash, ok.group_idx)? != k {
        return Err(KeyError::InvalidKeyId(k.to_string()));
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests/key.rs"]
mod tests;
