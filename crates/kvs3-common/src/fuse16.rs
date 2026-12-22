use base64::Engine as _;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::xxh3::xxh3_u64_with_seed;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum FuseError {
    #[error("invalid filter snapshot: {0}")]
    Invalid(String),
    #[error("filter build failed")]
    BuildFailed,
}

/// Wire format used by kvcat snapshot and kvcat-meta snap-latest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FilterSnapshot {
    pub kind: String,
    pub seed: u64,
    pub segment_length: u32,
    /// base64 of little-endian u16 array, length 3*segment_length+8.
    pub fingerprints: String,
}

/// Binary fuse filter with 16-bit fingerprints and 3 slots per key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fuse16 {
    pub seed: u64,
    pub segment_length: u32,
    pub fingerprints: Vec<u16>,
}

impl Fuse16 {
    pub fn fingerprint(seed: u64, key: &[u8]) -> (u64, u16) {
        let h = xxh3_u64_with_seed(key, seed);
        let fold = ((h >> 48) ^ (h >> 32) ^ (h >> 16) ^ h) as u16;
        (h, fold)
    }

    fn indices(h: u64, l: u32) -> [usize; 3] {
        let l64 = l as u64;
        let i0 = (h % l64) as usize;
        let i1 = ((h >> 21) % l64) as usize + l as usize;
        let i2 = ((h >> 42) % l64) as usize + 2 * l as usize;
        [i0, i1, i2]
    }

    pub fn segment_for_keys(n: usize) -> u32 {
        let min = (n as f64 * 1.15 / 3.0).ceil() as u32;
        let mut l = 4u32;
        while l < min.max(4) {
            l = l.saturating_mul(2);
        }
        l
    }

    pub fn build(keys: &[Vec<u8>]) -> Result<Self, FuseError> {
        if keys.is_empty() {
            return Ok(Self {
                seed: 1,
                segment_length: 4,
                fingerprints: vec![0; 20],
            });
        }
        let mut l = Self::segment_for_keys(keys.len());
        for attempt in 0..8u64 {
            let seed = attempt.wrapping_mul(0x9E3779B97F4A7C15).wrapping_add(1);
            if let Ok(f) = Self::build_with_seed(keys, seed, l) {
                return Ok(f);
            }
            if attempt % 2 == 1 {
                l = l.saturating_mul(2);
            }
        }
        Err(FuseError::BuildFailed)
    }

    pub fn build_with_seed(keys: &[Vec<u8>], seed: u64, l: u32) -> Result<Self, FuseError> {
        if l < 2 || !l.is_power_of_two() {
            return Err(FuseError::Invalid(
                "segment_length must be a power of two >= 2".into(),
            ));
        }
        let size = 3 * l as usize + 8;
        let n = keys.len();
        let mut degree = vec![0u8; size];
        let mut xorfp = vec![0u16; size];
        let mut xorid = vec![0u32; size];
        let mut items: Vec<([usize; 3], u16)> = Vec::with_capacity(n);
        for (id, key) in keys.iter().enumerate() {
            let (h, fp) = Self::fingerprint(seed, key);
            let idx = Self::indices(h, l);
            items.push((idx, fp));
            for &slot in &idx {
                if degree[slot] == u8::MAX {
                    return Err(FuseError::BuildFailed);
                }
                degree[slot] += 1;
                xorfp[slot] ^= fp;
                xorid[slot] ^= id as u32;
            }
        }
        let mut queue: Vec<usize> = (0..size).filter(|&s| degree[s] == 1).collect();
        let mut peeled: Vec<(usize, usize)> = Vec::with_capacity(n);
        let mut qhead = 0;
        while qhead < queue.len() {
            let slot = queue[qhead];
            qhead += 1;
            if degree[slot] != 1 {
                continue;
            }
            let id = xorid[slot] as usize;
            if id >= n {
                return Err(FuseError::BuildFailed);
            }
            let (idx, _fp) = items[id];
            if !idx.contains(&slot) {
                return Err(FuseError::BuildFailed);
            }
            peeled.push((id, slot));
            for &s in &idx {
                degree[s] -= 1;
                xorfp[s] ^= items[id].1;
                xorid[s] ^= id as u32;
                if degree[s] == 1 {
                    queue.push(s);
                }
            }
        }
        if peeled.len() != n {
            return Err(FuseError::BuildFailed);
        }
        let mut fingerprints = vec![0u16; size];
        for &(id, slot) in peeled.iter().rev() {
            let (idx, fp) = items[id];
            let mut target = fp;
            for &s in &idx {
                if s != slot {
                    target ^= fingerprints[s];
                }
            }
            fingerprints[slot] = target;
        }
        Ok(Self {
            seed,
            segment_length: l,
            fingerprints,
        })
    }

    pub fn contains(&self, key: &[u8]) -> bool {
        let (h, fp) = Self::fingerprint(self.seed, key);
        let [i0, i1, i2] = Self::indices(h, self.segment_length);
        if i2 >= self.fingerprints.len() {
            return false;
        }
        (self.fingerprints[i0] ^ self.fingerprints[i1] ^ self.fingerprints[i2]) == fp
    }

    pub fn to_snapshot(&self) -> FilterSnapshot {
        let mut bytes = Vec::with_capacity(self.fingerprints.len() * 2);
        for fp in &self.fingerprints {
            bytes.extend_from_slice(&fp.to_le_bytes());
        }
        FilterSnapshot {
            kind: "fuse16".to_string(),
            seed: self.seed,
            segment_length: self.segment_length,
            fingerprints: base64::engine::general_purpose::STANDARD.encode(bytes),
        }
    }

    pub fn from_snapshot(snap: &FilterSnapshot) -> Result<Self, FuseError> {
        if snap.kind != "fuse16" {
            return Err(FuseError::Invalid(format!(
                "unsupported kind {}",
                snap.kind
            )));
        }
        if !snap.segment_length.is_power_of_two() || snap.segment_length < 2 {
            return Err(FuseError::Invalid("bad segment_length".into()));
        }
        let raw = base64::engine::general_purpose::STANDARD
            .decode(snap.fingerprints.as_bytes())
            .map_err(|e| FuseError::Invalid(e.to_string()))?;
        if raw.len() % 2 != 0 {
            return Err(FuseError::Invalid("odd fingerprint byte length".into()));
        }
        let expected = 3 * snap.segment_length as usize + 8;
        let fps: Vec<u16> = raw
            .chunks(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        if fps.len() != expected {
            return Err(FuseError::Invalid(format!(
                "expected {expected} fingerprints, got {}",
                fps.len()
            )));
        }
        Ok(Self {
            seed: snap.seed,
            segment_length: snap.segment_length,
            fingerprints: fps,
        })
    }

    pub fn from_raw(
        seed: u64,
        segment_length: u32,
        fingerprints: Vec<u16>,
    ) -> Result<Self, FuseError> {
        if !segment_length.is_power_of_two() || segment_length < 2 {
            return Err(FuseError::Invalid("bad segment_length".into()));
        }
        let expected = 3 * segment_length as usize + 8;
        if fingerprints.len() != expected {
            return Err(FuseError::Invalid(format!(
                "expected {expected} fingerprints, got {}",
                fingerprints.len()
            )));
        }
        Ok(Self {
            seed,
            segment_length,
            fingerprints,
        })
    }

    pub fn approx_bytes(&self) -> usize {
        self.fingerprints.len() * 2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(n: usize) -> Vec<Vec<u8>> {
        (0..n).map(|i| format!("key-{i}").into_bytes()).collect()
    }

    #[test]
    fn build_and_query_no_false_negatives() {
        let ks = keys(2000);
        let f = Fuse16::build(&ks).unwrap();
        for k in &ks {
            assert!(
                f.contains(k),
                "false negative for {:?}",
                String::from_utf8_lossy(k)
            );
        }
        assert_eq!(f.fingerprints.len(), 3 * f.segment_length as usize + 8);
    }

    #[test]
    fn false_positive_rate_is_bounded() {
        let ks = keys(10000);
        let f = Fuse16::build(&ks).unwrap();
        let mut fp = 0;
        let probes = 20000;
        for i in 0..probes {
            let k = format!("absent-{i}").into_bytes();
            if f.contains(&k) {
                fp += 1;
            }
        }
        // Expected ~2^-16; allow generous bound while still catching broken filters.
        assert!(fp < 20, "too many false positives: {fp}/{probes}");
    }

    #[test]
    fn snapshot_roundtrip_and_validation() {
        let ks = keys(100);
        let f = Fuse16::build(&ks).unwrap();
        let snap = f.to_snapshot();
        assert_eq!(snap.kind, "fuse16");
        let g = Fuse16::from_snapshot(&snap).unwrap();
        assert_eq!(f, g);
        for k in &ks {
            assert!(g.contains(k));
        }

        let mut bad = snap.clone();
        bad.kind = "other".into();
        assert!(matches!(
            Fuse16::from_snapshot(&bad),
            Err(FuseError::Invalid(_))
        ));
        let mut bad = snap.clone();
        bad.segment_length = 3;
        assert!(matches!(
            Fuse16::from_snapshot(&bad),
            Err(FuseError::Invalid(_))
        ));
        let mut bad = snap.clone();
        bad.fingerprints = "!!!".into();
        assert!(matches!(
            Fuse16::from_snapshot(&bad),
            Err(FuseError::Invalid(_))
        ));
        let mut bad = snap.clone();
        bad.fingerprints = base64::engine::general_purpose::STANDARD.encode([1u8, 2, 3]);
        assert!(matches!(
            Fuse16::from_snapshot(&bad),
            Err(FuseError::Invalid(_))
        ));
        let mut bad = snap.clone();
        bad.fingerprints = base64::engine::general_purpose::STANDARD.encode([0u8; 4]);
        assert!(matches!(
            Fuse16::from_snapshot(&bad),
            Err(FuseError::Invalid(_))
        ));
    }

    #[test]
    fn empty_filter_has_no_hits() {
        let f = Fuse16::build(&[]).unwrap();
        assert!(!f.contains(b"anything"));
        assert_eq!(f.approx_bytes(), 40);
    }

    #[test]
    fn build_errors_and_retries() {
        assert!(matches!(
            Fuse16::build_with_seed(&keys(2), 1, 3),
            Err(FuseError::Invalid(_))
        ));
        assert!(matches!(
            Fuse16::build_with_seed(&keys(2), 1, 1),
            Err(FuseError::Invalid(_))
        ));
        // An overloaded filter cannot be peeled.
        let many = keys(40);
        assert!(matches!(
            Fuse16::build_with_seed(&many, 7, 4),
            Err(FuseError::BuildFailed)
        ));
        // Build() grows segment length until it succeeds even for dense inputs.
        let f = Fuse16::build(&many).unwrap();
        for k in &many {
            assert!(f.contains(k));
        }
        assert_eq!(Fuse16::segment_for_keys(0), 4);
        assert_eq!(Fuse16::segment_for_keys(3), 4);
    }

    #[test]
    fn deterministic_vector() {
        // Test vector pinned with code: build must be deterministic.
        let f = Fuse16::build_with_seed(&keys(10), 42, 8).unwrap();
        let snap = f.to_snapshot();
        assert_eq!(snap.seed, 42);
        assert_eq!(snap.segment_length, 8);
        let again = Fuse16::build_with_seed(&keys(10), 42, 8).unwrap();
        assert_eq!(f, again);
        assert_eq!(snap.kind, "fuse16");
    }

    #[test]
    fn out_of_range_query_is_false() {
        let f = Fuse16 {
            seed: 1,
            segment_length: 4,
            fingerprints: vec![0; 8],
        };
        assert!(!f.contains(b"abc"));
    }
}
