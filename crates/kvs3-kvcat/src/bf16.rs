//! Three-way binary fuse filter (`bf16`, CP-05).
//!
//! Keys are the raw 36-byte vLLM OffloadKey bytes; the xxh3 hash is computed
//! once per key and retries only re-run the cheap seed mix.

use kvs3_common::xxh3::xxh3_u64;

#[inline]
fn mix(mut k: u64, seed: u64) -> u64 {
    k ^= seed;
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    k ^= k >> 33;
    k
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bf16 {
    pub seed: u64,
    pub segment_length: u32,
    pub segment_count_length: u32,
    pub fps: Vec<u16>,
}

fn sizing(n: usize) -> (u32, f64) {
    let nf = if n <= 1 { 2.0 } else { n as f64 };
    let e = nf.ln() / 3.33f64.ln();
    let s = (0.875 + 0.25 * 1_000_000f64.ln() / nf.ln()).max(1.125);
    let (exp, factor) = if n < 131_072 {
        ((e + 3.25).floor(), s + 0.10)
    } else if n < 2_097_152 {
        ((e + 2.5).floor(), s + 0.03)
    } else {
        ((e + 2.25).floor().min(18.0), s)
    };
    let l = 1u32.checked_shl(exp.max(1.0) as u32).unwrap_or(1 << 18);
    (l, factor)
}

impl Bf16 {
    pub fn slots(&self, h: u64) -> [u32; 3] {
        let scl = self.segment_count_length;
        let a = (((h as u128) * (scl as u128)) >> 64) as u32;
        let l = self.segment_length;
        let m = l - 1;
        let b = (a + l) ^ (((h >> 18) as u32) & m);
        let c = (a + 2 * l) ^ ((h as u32) & m);
        [a, b, c]
    }

    pub fn contains_hash(&self, h0: u64) -> bool {
        let h = mix(h0, self.seed);
        let [a, b, c] = self.slots(h);
        match (
            self.fps.get(a as usize),
            self.fps.get(b as usize),
            self.fps.get(c as usize),
        ) {
            (Some(x), Some(y), Some(z)) => (x ^ y ^ z) == (h ^ (h >> 32)) as u16,
            _ => false,
        }
    }

    pub fn contains(&self, key: &[u8; 36]) -> bool {
        self.contains_hash(xxh3_u64(key))
    }

    fn seed_for(attempt: u64) -> u64 {
        mix(0x9E37_79B9_7F4A_7C15u64.wrapping_mul(attempt + 1), 0)
    }

    fn try_build(hashes: &[u64], seed: u64, l: u32, scl: u32, fp_len: usize) -> Option<Self> {
        let n = hashes.len();
        let mut degree = vec![0u8; fp_len];
        let mut xorfp = vec![0u16; fp_len];
        let mut xorid = vec![0u32; fp_len];
        let mut items: Vec<([u32; 3], u16)> = Vec::with_capacity(n);
        let m = l - 1;
        for (id, &h0) in hashes.iter().enumerate() {
            let h = mix(h0, seed);
            let a = (((h as u128) * (scl as u128)) >> 64) as u32;
            let idx = [
                a,
                (a + l) ^ (((h >> 18) as u32) & m),
                (a + 2 * l) ^ ((h as u32) & m),
            ];
            if idx.iter().any(|&s| s as usize >= fp_len) {
                return None;
            }
            let fp = (h ^ (h >> 32)) as u16;
            items.push((idx, fp));
            for &s in &idx {
                if degree[s as usize] == u8::MAX {
                    return None;
                }
                degree[s as usize] += 1;
                xorfp[s as usize] ^= fp;
                xorid[s as usize] ^= id as u32;
            }
        }
        let mut queue: Vec<usize> = (0..fp_len).filter(|&s| degree[s] == 1).collect();
        let mut peeled: Vec<(usize, usize)> = Vec::with_capacity(n);
        let mut qhead = 0usize;
        while qhead < queue.len() {
            let slot = queue[qhead];
            qhead += 1;
            if degree[slot] != 1 {
                continue;
            }
            let id = xorid[slot] as usize;
            if id >= n {
                return None;
            }
            let (idx, _fp) = items[id];
            if !idx.contains(&(slot as u32)) {
                return None;
            }
            peeled.push((id, slot));
            for &s in &idx {
                let si = s as usize;
                degree[si] = degree[si].saturating_sub(1);
                xorfp[si] ^= items[id].1;
                xorid[si] ^= id as u32;
                if degree[si] == 1 {
                    queue.push(si);
                }
            }
        }
        if peeled.len() != n {
            return None;
        }
        let mut fps = vec![0u16; fp_len];
        for &(id, slot) in peeled.iter().rev() {
            let (idx, fp) = items[id];
            let mut target = fp;
            for &s in &idx {
                if s as usize != slot {
                    target ^= fps[s as usize];
                }
            }
            fps[slot] = target;
        }
        Some(Self {
            seed,
            segment_length: l,
            segment_count_length: scl,
            fps,
        })
    }

    pub fn build(keys: &[[u8; 36]]) -> Result<Self, String> {
        let n = keys.len();
        let mut hashes: Vec<u64> = keys.iter().map(|k| xxh3_u64(k)).collect();
        let (l, factor) = sizing(n);
        let target = ((n.max(1) as f64) * factor).ceil() as usize;
        let seg_count = (target / l as usize).max(1);
        let fp_len = (seg_count + 2) * l as usize;
        let scl = (fp_len - 2 * l as usize) as u32;
        for attempt in 0..6u64 {
            if attempt >= 2 {
                hashes.sort_unstable();
                hashes.dedup();
            }
            let seed = Self::seed_for(attempt);
            if let Some(f) = Self::try_build(&hashes, seed, l, scl, fp_len) {
                return Ok(f);
            }
        }
        Err("bf16 build failed".into())
    }

    pub fn from_raw(seed: u64, segment_length: u32, fps: Vec<u16>) -> Result<Self, String> {
        if segment_length < 2 || !segment_length.is_power_of_two() {
            return Err("bad segment_length".into());
        }
        let l = segment_length as usize;
        if fps.len() <= 2 * l || !fps.len().is_multiple_of(l) {
            return Err("fp_len invalid".into());
        }
        Ok(Self {
            seed,
            segment_length,
            segment_count_length: (fps.len() - 2 * l) as u32,
            fps,
        })
    }

    pub fn bytes_per_key(&self, n: usize) -> f64 {
        if n == 0 {
            0.0
        } else {
            (self.fps.len() * 2) as f64 / n as f64
        }
    }

    /// Approximate serialized length (bytes).
    pub fn approx_bytes(&self) -> usize {
        self.fps.len() * 2
    }
}

#[cfg(test)]
#[path = "tests/bf16.rs"]
mod tests;

/// Convert a kvcat key-id string `{hex}-g{group}` into the 36-byte OffloadKey
/// bytes (32-byte hash followed by big-endian group index).
pub fn key_to_id(key: &str) -> Option<[u8; 36]> {
    let (hex_part, group_part) = key.rsplit_once("-g")?;
    let bytes = hex::decode(hex_part).ok()?;
    if bytes.len() != 32 {
        return None;
    }
    let group: u32 = group_part.parse().ok()?;
    let mut out = [0u8; 36];
    out[..32].copy_from_slice(&bytes);
    out[32..].copy_from_slice(&group.to_be_bytes());
    Some(out)
}

/// Encode a `bf16` snapshot (§3.2 (6)): flags bit1, timeline, bf16 filter and
/// trailing crc32 over all preceding bytes.
pub fn encode_snapshot_bf16(
    ns: &str,
    seq: u64,
    keys: u64,
    built_at_ms: u64,
    timeline: u64,
    filter: &Bf16,
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"KVS3SNP2");
    out.push(0b11);
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&keys.to_le_bytes());
    out.extend_from_slice(&built_at_ms.to_le_bytes());
    out.extend_from_slice(&(ns.len() as u32).to_le_bytes());
    out.extend_from_slice(ns.as_bytes());
    out.extend_from_slice(&timeline.to_le_bytes());
    out.extend_from_slice(&filter.seed.to_le_bytes());
    out.extend_from_slice(&filter.segment_length.to_le_bytes());
    out.extend_from_slice(&4u32.to_le_bytes());
    out.extend_from_slice(b"bf16");
    out.extend_from_slice(&(filter.fps.len() as u32).to_le_bytes());
    for fp in &filter.fps {
        out.extend_from_slice(&fp.to_le_bytes());
    }
    let crc = crc32fast::hash(&out);
    out.extend_from_slice(&crc.to_le_bytes());
    out
}
