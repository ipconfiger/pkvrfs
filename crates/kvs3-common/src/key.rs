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

pub fn parse_key_id(k: &str) -> Result<OffloadKey, KeyError> {
    let idx = k
        .rfind("-g")
        .ok_or_else(|| KeyError::InvalidKeyId(k.to_string()))?;
    let (hex_part, group_part) = k.split_at(idx);
    let group_str = &group_part[2..];
    if hex_part.is_empty() {
        return Err(KeyError::InvalidKeyId(k.to_string()));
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

/// Object key: kv/<ns_id>/<hex[0..2]>/<hex[2..4]>/<hex>-g<group>.kv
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
    let ok = parse_key_id(stem)?;
    let hex_hash = hex::encode(&ok.block_hash);
    if hex_hash.len() < 4 {
        return Err(KeyError::InvalidObjectKey(object.to_string()));
    }
    if parts[2] != &hex_hash[0..2] || parts[3] != &hex_hash[2..4] {
        return Err(KeyError::InvalidObjectKey(object.to_string()));
    }
    Ok((ns_id, ok.block_hash, ok.group_idx))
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
mod tests {
    use super::*;

    fn hash(n: u8) -> Vec<u8> {
        (0..32).map(|i| n.wrapping_add(i)).collect()
    }

    #[test]
    fn roundtrip_offload_key() {
        let h = hash(1);
        let ok = OffloadKey {
            block_hash: h.clone(),
            group_idx: 3,
        };
        let bytes = ok.to_bytes();
        assert_eq!(OffloadKey::from_bytes(&bytes).unwrap(), ok);
        assert_eq!(bytes.len(), 36);
        assert_eq!(&bytes[32..], &[0, 0, 0, 3]);
    }

    #[test]
    fn short_offload_key_rejected() {
        assert!(matches!(
            OffloadKey::from_bytes(&[1, 2, 3]),
            Err(KeyError::InvalidKeyId(_))
        ));
        // 4 bytes endpoints -> empty hash
        assert!(matches!(
            OffloadKey::from_bytes(&[0, 0, 0, 1]),
            Err(KeyError::ShortHash(0))
        ));
    }

    #[test]
    fn key_id_format_and_parse() {
        let h = hash(9);
        let k = key_id(&h, 2).unwrap();
        assert!(k.ends_with("-g2"));
        let parsed = parse_key_id(&k).unwrap();
        assert_eq!(parsed.block_hash, h);
        assert_eq!(parsed.group_idx, 2);
        let offload = OffloadKey {
            block_hash: h,
            group_idx: 2,
        }
        .to_bytes();
        assert_eq!(key_id_from_offload(&offload).unwrap(), k);
        assert!(validate_key_id(&k).is_ok());
    }

    #[test]
    fn invalid_key_ids() {
        assert!(matches!(
            parse_key_id("abc"),
            Err(KeyError::InvalidKeyId(_))
        ));
        assert!(matches!(
            parse_key_id("-g1"),
            Err(KeyError::InvalidKeyId(_))
        ));
        assert!(matches!(parse_key_id("zz-g1"), Err(KeyError::Hex(_))));
        assert!(matches!(
            parse_key_id("ab-gx"),
            Err(KeyError::InvalidGroup(_))
        ));
        assert!(validate_key_id("abc-g1").is_err());
        assert!(matches!(validate_key_id(""), Err(KeyError::NamingRule(_))));
        assert!(matches!(
            validate_key_id("/a-g1"),
            Err(KeyError::NamingRule(_))
        ));
        assert!(matches!(
            validate_key_id("a//b-g1"),
            Err(KeyError::NamingRule(_))
        ));
    }

    #[test]
    fn object_key_format() {
        let h = hash(0xab);
        let obj = object_key("3f9a000000000000", &h, 0).unwrap();
        let hex_h = hex::encode(&h);
        assert_eq!(
            obj,
            format!(
                "kv/3f9a000000000000/{}/{}/{}-g0.kv",
                &hex_h[0..2],
                &hex_h[2..4],
                hex_h
            )
        );
        assert!(!obj.contains("//"));
        assert!(!obj.starts_with('/'));
        let (ns, bh, g) = parse_object_key(&obj).unwrap();
        assert_eq!(ns, "3f9a000000000000");
        assert_eq!(bh, h);
        assert_eq!(g, 0);
        let offload = OffloadKey {
            block_hash: h,
            group_idx: 0,
        }
        .to_bytes();
        assert_eq!(
            object_key_from_offload("3f9a000000000000", &offload).unwrap(),
            obj
        );
    }

    #[test]
    fn object_key_errors() {
        assert!(matches!(
            object_key("ns", &[1], 0),
            Err(KeyError::ShortHash(1))
        ));
        assert!(matches!(parse_object_key(""), Err(KeyError::NamingRule(_))));
        assert!(matches!(
            parse_object_key("/kv/a/b/c/d.kv"),
            Err(KeyError::NamingRule(_))
        ));
        assert!(matches!(
            parse_object_key("kv/ns//b/c-g0.kv"),
            Err(KeyError::NamingRule(_))
        ));
        assert!(matches!(
            parse_object_key("kv/ns/aa/bb/cc-g0.kv"),
            Err(KeyError::InvalidObjectKey(_))
        ));
        assert!(matches!(
            parse_object_key("other/ns/aa/bb/cc-g0.kv"),
            Err(KeyError::InvalidObjectKey(_))
        ));
        assert!(matches!(
            parse_object_key("kv/ns/aa/bb/cc-g0.txt"),
            Err(KeyError::InvalidObjectKey(_))
        ));
        let h = hash(0x12);
        let hx = hex::encode(&h);
        let bad = format!("kv/ns/zz/{}/{}-g0.kv", &hx[2..4], hx);
        assert!(matches!(
            parse_object_key(&bad),
            Err(KeyError::InvalidObjectKey(_))
        ));
        assert!(matches!(
            validate_object_key("a\0b"),
            Err(KeyError::NamingRule(_))
        ));
    }

    #[test]
    fn key_id_into_matches_string_and_checks_capacity() {
        let h = hash(0x5a);
        let expected = key_id(&h, 123456).unwrap();
        let offload = OffloadKey {
            block_hash: h.clone(),
            group_idx: 123456,
        }
        .to_bytes();
        let mut buf = [0u8; 128];
        let n = key_id_from_offload_into(&offload, &mut buf).unwrap();
        assert_eq!(&buf[..n], expected.as_bytes());
        assert_eq!(n, expected.len());
        // Group 0 and u32::MAX formatting.
        for g in [0u32, 1, 9, 10, 99, 100, 123456, u32::MAX] {
            let exp = key_id(&h, g).unwrap();
            let mut b = [0u8; 96];
            let n = key_id_from_offload_into(
                &OffloadKey {
                    block_hash: h.clone(),
                    group_idx: g,
                }
                .to_bytes(),
                &mut b,
            )
            .unwrap();
            assert_eq!(&b[..n], exp.as_bytes());
        }
        let mut small = [0u8; 4];
        assert!(matches!(
            key_id_from_offload_into(&offload, &mut small),
            Err(KeyError::BufferTooSmall(_))
        ));
        assert!(matches!(
            key_id_from_offload_into(&[1, 2, 3], &mut buf),
            Err(KeyError::InvalidKeyId(_))
        ));
        assert!(matches!(
            key_id_from_offload_into(&[0, 0, 0, 1], &mut buf),
            Err(KeyError::ShortHash(0))
        ));
        assert!(matches!(
            key_id_into(&[], 0, &mut buf),
            Err(KeyError::ShortHash(0))
        ));
    }

    #[test]
    fn object_key_from_offload_into_matches_string_and_validates() {
        let h = hash(0x3f);
        for g in [0u32, 1, 9, 10, 123456, u32::MAX] {
            let offload = OffloadKey {
                block_hash: h.clone(),
                group_idx: g,
            }
            .to_bytes();
            let expected = object_key_from_offload("3f9a000000000000", &offload).unwrap();
            let mut buf = [0u8; 256];
            let n = object_key_from_offload_into("3f9a000000000000", &offload, &mut buf).unwrap();
            assert_eq!(&buf[..n], expected.as_bytes());
            assert_eq!(n, expected.len());
            // Exact-size buffer works; one byte short fails.
            let mut exact = vec![0u8; n];
            assert_eq!(
                object_key_from_offload_into("3f9a000000000000", &offload, &mut exact).unwrap(),
                n
            );
            let mut small = vec![0u8; n - 1];
            assert!(matches!(
                object_key_from_offload_into("3f9a000000000000", &offload, &mut small),
                Err(KeyError::BufferTooSmall(need)) if need == n
            ));
        }
        // Short hashes: 1-byte hash has hex length 2 < 4.
        let one_byte = OffloadKey {
            block_hash: vec![1],
            group_idx: 0,
        }
        .to_bytes();
        let mut buf = [0u8; 128];
        assert!(matches!(
            object_key_from_offload_into("ns", &one_byte, &mut buf),
            Err(KeyError::ShortHash(1))
        ));
        assert!(matches!(
            object_key_from_offload_into("ns", &[1, 2, 3], &mut buf),
            Err(KeyError::InvalidKeyId(_))
        ));
        assert!(matches!(
            object_key_from_offload_into("ns", &[0, 0, 0, 1], &mut buf),
            Err(KeyError::ShortHash(0))
        ));
        // Invalid ns inputs mirror validate_object_key naming rules.
        let valid_offload = OffloadKey {
            block_hash: hash(1),
            group_idx: 0,
        }
        .to_bytes();
        for bad_ns in ["", "/lead", "trail/", "a//b", "a\0b"] {
            let expected = object_key_from_offload(bad_ns, &valid_offload).unwrap_err();
            let got = object_key_from_offload_into(bad_ns, &valid_offload, &mut buf).unwrap_err();
            assert!(matches!(got, KeyError::NamingRule(_)));
            assert_eq!(format!("{got}"), format!("{expected}"));
        }
    }

    #[test]
    fn different_groups_different_objects() {
        let h = hash(1);
        assert_ne!(
            object_key("nsx", &h, 0).unwrap(),
            object_key("nsx", &h, 1).unwrap()
        );
    }
}
