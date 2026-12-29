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

/// Precomputed filter positions for one key (DP-08).
#[derive(Clone, Copy, Debug)]
pub struct Loc {
    pub fp: u16,
    pub i0: usize,
    pub i1: usize,
    pub i2: usize,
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

    #[inline(always)]
    fn mod_l(x: u64, l: u32) -> usize {
        if l.is_power_of_two() {
            (x & (l as u64 - 1)) as usize
        } else {
            (x % l as u64) as usize
        }
    }

    fn indices(h: u64, l: u32) -> [usize; 3] {
        let i0 = Self::mod_l(h, l);
        let i1 = Self::mod_l(h >> 21, l) + l as usize;
        let i2 = Self::mod_l(h >> 42, l) + 2 * l as usize;
        [i0, i1, i2]
    }

    /// Located filter slots for one key; prefetch the three fingerprints
    /// before the call to overlap memory latency (DP-08).
    pub fn locate(&self, key: &[u8]) -> Loc {
        let (h, fp) = Self::fingerprint(self.seed, key);
        let [i0, i1, i2] = Self::indices(h, self.segment_length);
        Loc { fp, i0, i1, i2 }
    }

    pub fn prefetch(&self, loc: &Loc) {
        #[cfg(target_arch = "x86_64")]
        {
            // Prefetch the three 16-bit fingerprint slots into cache.
            if loc.i2 < self.fingerprints.len() {
                unsafe {
                    std::arch::x86_64::_mm_prefetch(
                        self.fingerprints.as_ptr().add(loc.i0) as *const i8,
                        std::arch::x86_64::_MM_HINT_T0,
                    );
                    std::arch::x86_64::_mm_prefetch(
                        self.fingerprints.as_ptr().add(loc.i1) as *const i8,
                        std::arch::x86_64::_MM_HINT_T0,
                    );
                    std::arch::x86_64::_mm_prefetch(
                        self.fingerprints.as_ptr().add(loc.i2) as *const i8,
                        std::arch::x86_64::_MM_HINT_T0,
                    );
                }
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = loc;
    }

    pub fn contains_loc(&self, loc: &Loc) -> bool {
        if loc.i2 >= self.fingerprints.len() {
            return false;
        }
        (self.fingerprints[loc.i0] ^ self.fingerprints[loc.i1] ^ self.fingerprints[loc.i2])
            == loc.fp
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
        let loc = self.locate(key);
        self.contains_loc(&loc)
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
#[path = "tests/fuse16.rs"]
mod tests;
