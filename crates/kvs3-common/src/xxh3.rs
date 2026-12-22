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

/// keyed-BLAKE3 MAC used by the optional kv-mac header.
pub fn kv_mac_hex(key: &[u8], ns_id: &str, key_id: &str, xxh3: &str) -> String {
    use sha2::{Digest as _, Sha256};
    let digest = Sha256::digest(key);
    let mut k = [0u8; 32];
    k.copy_from_slice(&digest);
    let mut h = blake3::Hasher::new_keyed(&k);
    h.update(ns_id.as_bytes());
    h.update(key_id.as_bytes());
    h.update(xxh3.as_bytes());
    h.finalize().to_hex().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_vector() {
        assert_eq!(xxh3_hex(b""), "2d06800538d394c2");
    }

    #[test]
    fn known_vectors() {
        assert_eq!(xxh3_hex(b"hello"), "9555e8555c62dcfd");
        assert_eq!(xxh3_u64(b"hello"), 0x9555e8555c62dcfd);
        assert_eq!(xxh3_hex(b"world").len(), 16);
    }

    #[test]
    fn seeded_differs() {
        assert_ne!(xxh3_u64_with_seed(b"abc", 1), xxh3_u64_with_seed(b"abc", 2));
    }

    #[test]
    fn mac_is_stable_and_keyed() {
        let a = kv_mac_hex(b"key-one", "ns", "k", "xx");
        let b = kv_mac_hex(b"key-one", "ns", "k", "xx");
        let c = kv_mac_hex(b"key-two", "ns", "k", "xx");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), 64);
        // Long keys are handled as well.
        assert_eq!(kv_mac_hex(&[7u8; 64], "ns", "k", "xx").len(), 64);
    }
}
