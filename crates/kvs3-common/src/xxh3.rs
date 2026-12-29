/// xxh3-64 helpers for object body checksums.
pub fn xxh3_u64(data: &[u8]) -> u64 {
    xxhash_rust::xxh3::xxh3_64(data)
}

/// Lower-case, zero-padded 16 hex digit representation.
pub fn xxh3_hex(data: &[u8]) -> String {
    format!("{:016x}", xxh3_u64(data))
}

pub fn xxh3_u64_with_seed(data: &[u8], seed: u64) -> u64 {
    xxhash_rust::xxh3::xxh3_64_with_seed(data, seed)
}

/// Derive the 32-byte blake3 key from the configured kv-mac secret once.
/// Callers that process many objects (PUT jobs, GET request setup) can derive
/// this once and use `kv_mac_hex_with_key` per object instead of re-hashing
/// the secret every time.
pub fn kv_mac_key_from_secret(secret: &[u8]) -> [u8; 32] {
    use sha2::{Digest as _, Sha256};
    let digest = Sha256::digest(secret);
    let mut k = [0u8; 32];
    k.copy_from_slice(&digest);
    k
}

/// keyed-BLAKE3 MAC using a pre-derived key.
pub fn kv_mac_hex_with_key(key: &[u8; 32], ns_id: &str, key_id: &str, xxh3: &str) -> String {
    let mut h = blake3::Hasher::new_keyed(key);
    h.update(ns_id.as_bytes());
    h.update(key_id.as_bytes());
    h.update(xxh3.as_bytes());
    hex::encode(h.finalize().as_bytes())
}

/// keyed-BLAKE3 MAC using a pre-derived key, written as 64 lowercase hex
/// bytes into a caller-provided stack buffer (zero heap allocations for the
/// GET response header verification hot path).
pub fn kv_mac_hex_with_key_into(
    key: &[u8; 32],
    ns_id: &str,
    key_id: &str,
    xxh3: &str,
    out: &mut [u8; 64],
) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut h = blake3::Hasher::new_keyed(key);
    h.update(ns_id.as_bytes());
    h.update(key_id.as_bytes());
    h.update(xxh3.as_bytes());
    let digest = h.finalize();
    for (i, b) in digest.as_bytes().iter().enumerate() {
        out[2 * i] = HEX[(b >> 4) as usize];
        out[2 * i + 1] = HEX[(b & 0x0f) as usize];
    }
}

/// keyed-BLAKE3 MAC used by the optional kv-mac header.
pub fn kv_mac_hex(key: &[u8], ns_id: &str, key_id: &str, xxh3: &str) -> String {
    let k = kv_mac_key_from_secret(key);
    kv_mac_hex_with_key(&k, ns_id, key_id, xxh3)
}

#[cfg(test)]
#[path = "tests/xxh3.rs"]
mod tests;
