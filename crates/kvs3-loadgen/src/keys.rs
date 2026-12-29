//! Deterministic key stream shared by gen-state, vs3, drive and audit.
//!
//! hash(i) = blake3("kvs3-load\0" || seed || i.to_le_bytes())
//! Each 400-object group is one 16-row shared prefix followed by 8 branches of
//! 48 rows. The tree shape is fully determined by the object index, so every
//! tool can derive parents/children without exchanging side tables.

use std::collections::HashMap;

pub const GROUP_SIZE: u64 = 400;
pub const GROUP_INDEX: u32 = 0;
const DOMAIN: &[u8] = b"kvs3-load\0";

#[derive(Clone, Debug)]
pub struct KeyStream {
    seed: Vec<u8>,
}

impl KeyStream {
    pub fn new(seed: &str) -> Self {
        Self {
            seed: seed.as_bytes().to_vec(),
        }
    }

    pub fn hash(&self, i: u64) -> [u8; 32] {
        let mut h = blake3::Hasher::new();
        h.update(DOMAIN);
        h.update(&self.seed);
        h.update(&i.to_le_bytes());
        *h.finalize().as_bytes()
    }

    pub fn hash_hex(&self, i: u64) -> String {
        hex::encode(self.hash(i))
    }

    /// kvcat key id: <64hex>-g0.
    pub fn key_id(&self, i: u64) -> String {
        format!("{}-g{}", self.hash_hex(i), GROUP_INDEX)
    }

    /// S3 object key in the configured data bucket: kv/{ns}/{h01}/{h23}/{kid}.kv
    pub fn object_key(&self, ns: &str, i: u64) -> String {
        let hx = self.hash_hex(i);
        format!(
            "kv/{ns}/{}/{}/{}-g{}.kv",
            &hx[0..2],
            &hx[2..4],
            hx,
            GROUP_INDEX
        )
    }

    /// Deterministic virtual object length (16–17 MiB rows).
    pub fn object_len(&self, i: u64) -> u32 {
        let h = self.hash(i);
        let v = u32::from_le_bytes([h[4], h[5], h[6], h[7]]) % (1024 * 1024);
        16 * 1024 * 1024 + v
    }

    pub fn pos(&self, i: u64) -> u32 {
        (i as u32).wrapping_mul(128)
    }

    pub fn t_store(&self, i: u64) -> u64 {
        1_700_000_000_000 + i
    }

    pub fn t_access(&self, i: u64) -> u64 {
        1_700_000_000_000 + i
    }

    /// Deterministic xxh3 metadata value (16 lowercase hex chars).
    pub fn xxh3_hex(&self, i: u64) -> String {
        let h = self.hash(i);
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"kvs3-load-xxh3\0");
        hasher.update(&h);
        let out = hasher.finalize();
        hex::encode(&out.as_bytes()[..8])
    }

    pub fn parent_key_id(&self, i: u64) -> Option<String> {
        parent(i).map(|p| self.key_id(p))
    }

    /// Actual child count for object i in a stream of n objects.
    #[cfg(test)]
    pub fn children_in(&self, i: u64, n: u64) -> u32 {
        if n >= GROUP_SIZE && i < (n / GROUP_SIZE) * GROUP_SIZE {
            return children(i);
        }
        let g = i / GROUP_SIZE * GROUP_SIZE;
        if g + GROUP_SIZE <= n {
            return children(i);
        }
        // Partial final group (at most 400 objects): count directly.
        let mut c = 0u32;
        for j in g..n {
            if parent(j) == Some(i) {
                c += 1;
            }
        }
        c
    }

    /// Convenience for streaming child_count serialization: partial final group
    /// counts are computed once per group.
    pub fn partial_group_counts(n: u64) -> HashMap<u64, u32> {
        let full_end = (n / GROUP_SIZE) * GROUP_SIZE;
        let mut counts = HashMap::new();
        if full_end >= n {
            return counts;
        }
        for j in full_end..n {
            if let Some(p) = parent(j) {
                *counts.entry(p).or_insert(0) += 1;
            }
        }
        counts
    }
}

/// i → parent object index; None for a group root.
pub fn parent(i: u64) -> Option<u64> {
    let (g, j) = (i / GROUP_SIZE * GROUP_SIZE, i % GROUP_SIZE);
    match j {
        0 => None,
        1..=15 => Some(g + j - 1),
        _ if (j - 16) % 48 == 0 => Some(g + 15),
        _ => Some(g + j - 1),
    }
}

/// Number of direct children for object i in a full group.
pub fn children(i: u64) -> u32 {
    match i % GROUP_SIZE {
        0..=14 => 1,
        15 => 8,
        j if (j - 16) % 48 == 47 => 0,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn en07_1_parent_children_inverse_and_leaves() {
        const N: u64 = 1_000_000;
        let mut counts = vec![0u32; N as usize];
        let mut roots = 0u64;
        for j in 0..N {
            match parent(j) {
                None => roots += 1,
                Some(p) => {
                    assert!(p < j, "parent must precede child: {j} -> {p}");
                    assert_eq!(p / GROUP_SIZE, j / GROUP_SIZE);
                    counts[p as usize] += 1;
                }
            }
        }
        let mut leaves = 0u64;
        for i in 0..N {
            assert_eq!(counts[i as usize], children(i), "i={i}");
            if children(i) == 0 {
                leaves += 1;
            }
        }
        assert_eq!(roots, N / GROUP_SIZE);
        assert_eq!(leaves * 100, N * 2, "leaves must be exactly 2%");
        // Group structure spot checks.
        assert_eq!(parent(0), None);
        assert_eq!(parent(15), Some(14));
        assert_eq!(parent(16), Some(15));
        assert_eq!(parent(63), Some(62));
        assert_eq!(parent(64), Some(15));
        assert_eq!(children(15), 8);
        assert_eq!(children(63), 0);
        assert_eq!(children(64), 1);
    }

    #[test]
    fn truncated_final_group_counts_are_actual() {
        let ks = KeyStream::new("0");
        let n = 430u64;
        assert_eq!(ks.children_in(15, n), 8);
        assert_eq!(ks.children_in(16, n), 1);
        assert_eq!(ks.children_in(415, n), 1);
        assert_eq!(ks.children_in(416, n), 1);
        assert_eq!(ks.children_in(429, n), 0);
        assert_eq!(ks.children_in(415, 416), 0);
    }

    #[test]
    fn deterministic_hash_and_keys() {
        let a = KeyStream::new("0");
        let b = KeyStream::new("0");
        let c = KeyStream::new("1");
        assert_eq!(a.hash(7), b.hash(7));
        assert_ne!(a.hash(7), c.hash(7));
        let k = a.key_id(7);
        assert!(k.ends_with("-g0"));
        assert_eq!(k.len(), 67);
        let ok = a.object_key("ns", 7);
        assert!(ok.starts_with("kv/ns/"));
        assert!(ok.ends_with("-g0.kv"));
    }
}
