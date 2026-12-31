//! xxh3-64 helpers for object body checksums.
//!
//! DP-13: fixed-length incremental XXH3-64 with runtime dispatch. The row
//! buffer is contiguous and its length is known, so the long-input path is
//! accumulated in 1,024-byte blocks as chunks arrive (hashing while hot in L2)
//! and finished without copying. AVX2 is selected at runtime on x86-64; the
//! portable path uses `xxhash-rust`'s streaming hasher and produces identical
//! digests.

const DEFAULT_SECRET: [u8; 192] = [
    0xb8, 0xfe, 0x6c, 0x39, 0x23, 0xa4, 0x4b, 0xbe, 0x7c, 0x01, 0x81, 0x2c, 0xf7, 0x21, 0xad, 0x1c,
    0xde, 0xd4, 0x6d, 0xe9, 0x83, 0x90, 0x97, 0xdb, 0x72, 0x40, 0xa4, 0xa4, 0xb7, 0xb3, 0x67, 0x1f,
    0xcb, 0x79, 0xe6, 0x4e, 0xcc, 0xc0, 0xe5, 0x78, 0x82, 0x5a, 0xd0, 0x7d, 0xcc, 0xff, 0x72, 0x21,
    0xb8, 0x08, 0x46, 0x74, 0xf7, 0x43, 0x24, 0x8e, 0xe0, 0x35, 0x90, 0xe6, 0x81, 0x3a, 0x26, 0x4c,
    0x3c, 0x28, 0x52, 0xbb, 0x91, 0xc3, 0x00, 0xcb, 0x88, 0xd0, 0x65, 0x8b, 0x1b, 0x53, 0x2e, 0xa3,
    0x71, 0x64, 0x48, 0x97, 0xa2, 0x0d, 0xf9, 0x4e, 0x38, 0x19, 0xef, 0x46, 0xa9, 0xde, 0xac, 0xd8,
    0xa8, 0xfa, 0x76, 0x3f, 0xe3, 0x9c, 0x34, 0x3f, 0xf9, 0xdc, 0xbb, 0xc7, 0xc7, 0x0b, 0x4f, 0x1d,
    0x8a, 0x51, 0xe0, 0x4b, 0xcd, 0xb4, 0x59, 0x31, 0xc8, 0x9f, 0x7e, 0xc9, 0xd9, 0x78, 0x73, 0x64,
    0xea, 0xc5, 0xac, 0x83, 0x34, 0xd3, 0xeb, 0xc3, 0xc5, 0x81, 0xa0, 0xff, 0xfa, 0x13, 0x63, 0xeb,
    0x17, 0x0d, 0xdd, 0x51, 0xb7, 0xf0, 0xda, 0x49, 0xd3, 0x16, 0x55, 0x26, 0x29, 0xd4, 0x68, 0x9e,
    0x2b, 0x16, 0xbe, 0x58, 0x7d, 0x47, 0xa1, 0xfc, 0x8f, 0xf8, 0xb8, 0xd1, 0x7a, 0xd0, 0x31, 0xce,
    0x45, 0xcb, 0x3a, 0x8f, 0x95, 0x16, 0x04, 0x28, 0xaf, 0xd7, 0xfb, 0xca, 0xbb, 0x4b, 0x40, 0x7e,
];

const PRIME32_1: u32 = 0x9E37_79B1;
const PRIME32_2: u32 = 0x85EB_CA77;
const PRIME32_3: u32 = 0xC2B2_AE3D;
const PRIME64_1: u64 = 0x9E37_79B1_85EB_CA87;
const PRIME64_2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const PRIME64_3: u64 = 0x1656_67B1_9E37_79F9;
const PRIME64_4: u64 = 0x85EB_CA77_C2B2_AE63;
const PRIME64_5: u64 = 0x27D4_EB2F_1656_67C5;

const MID_SIZE_MAX: usize = 240;
const STRIPE_LEN: usize = 64;
const ACC_NB: usize = 8;
const SECRET_CONSUME_RATE: usize = 8;
const SECRET_LASTACC_START: usize = 7;
const SECRET_MERGEACCS_START: usize = 11;
const BLOCK_LEN: usize = STRIPE_LEN * 16;

const INITIAL_ACC: [u64; 8] = [
    PRIME32_3 as u64,
    PRIME64_1,
    PRIME64_2,
    PRIME64_3,
    PRIME64_4,
    PRIME32_2 as u64,
    PRIME64_5,
    PRIME32_1 as u64,
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kernel {
    Avx2,
    Portable,
}

impl Kernel {
    pub fn as_str(self) -> &'static str {
        match self {
            Kernel::Avx2 => "avx2",
            Kernel::Portable => "portable",
        }
    }
}

/// True when the AVX2 kernel can execute on this CPU (x86/x86_64 only).
pub(crate) fn avx2_available() -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        std::arch::is_x86_feature_detected!("avx2")
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        false
    }
}

/// Select the hash kernel: AVX2 when the CPU supports it, portable otherwise.
/// `KVS3_XXH3=portable` forces the portable kernel for tests.
pub fn select_kernel() -> Kernel {
    if let Ok(v) = std::env::var("KVS3_XXH3") {
        if v.eq_ignore_ascii_case("portable") {
            return Kernel::Portable;
        }
    }
    if avx2_available() {
        Kernel::Avx2
    } else {
        Kernel::Portable
    }
}

#[inline(always)]
fn read_u64(data: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(data[off..off + 8].try_into().unwrap())
}

#[inline(always)]
fn mul128_fold64(lhs: u64, rhs: u64) -> u64 {
    let p = (lhs as u128) * (rhs as u128);
    (p as u64) ^ ((p >> 64) as u64)
}

#[inline(always)]
fn avalanche(mut v: u64) -> u64 {
    v ^= v >> 37;
    v = v.wrapping_mul(0x1656_6791_9E37_79F9);
    v ^ (v >> 32)
}

#[inline(always)]
#[allow(clippy::needless_range_loop)]
fn accumulate_512_scalar(acc: &mut [u64; 8], data: &[u8], secret: &[u8]) {
    for i in 0..ACC_NB {
        let data_val = read_u64(data, 8 * i);
        let data_key = data_val ^ read_u64(secret, 8 * i);
        acc[i ^ 1] = acc[i ^ 1].wrapping_add(data_val);
        acc[i] = acc[i].wrapping_add((data_key & 0xFFFF_FFFF) * (data_key >> 32));
    }
}

#[inline(always)]
#[allow(clippy::needless_range_loop)]
fn scramble_scalar(acc: &mut [u64; 8], secret: &[u8]) {
    for i in 0..ACC_NB {
        let mut v = acc[i] ^ (acc[i] >> 47);
        v ^= read_u64(secret, 8 * i);
        acc[i] = v.wrapping_mul(PRIME32_1 as u64);
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn accumulate_512_avx2(acc: &mut [u64; 8], data: &[u8], secret: &[u8]) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let ptr = acc.as_mut_ptr() as *mut __m256i;
    for idx in 0..2 {
        let d = _mm256_loadu_si256(data.as_ptr().add(idx * 32) as *const __m256i);
        let k = _mm256_loadu_si256(secret.as_ptr().add(idx * 32) as *const __m256i);
        let dk = _mm256_xor_si256(d, k);
        let dk_hi = _mm256_srli_epi64(dk, 32);
        let prod = _mm256_mul_epu32(dk, dk_hi);
        let swapped = _mm256_shuffle_epi32::<0x4E>(d);
        let sum = _mm256_add_epi64(*ptr.add(idx), swapped);
        *ptr.add(idx) = _mm256_add_epi64(prod, sum);
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn scramble_avx2(acc: &mut [u64; 8], secret: &[u8]) {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::*;

    let ptr = acc.as_mut_ptr() as *mut __m256i;
    let prime = _mm256_set1_epi32(PRIME32_1 as i32);
    for idx in 0..2 {
        let a = *ptr.add(idx);
        let shifted = _mm256_srli_epi64(a, 47);
        let x = _mm256_xor_si256(a, shifted);
        let k = _mm256_loadu_si256(secret.as_ptr().add(idx * 32) as *const __m256i);
        let dk = _mm256_xor_si256(x, k);
        let dk_hi = _mm256_srli_epi64(dk, 32);
        let lo = _mm256_mul_epu32(dk, prime);
        let hi = _mm256_mul_epu32(dk_hi, prime);
        *ptr.add(idx) = _mm256_add_epi64(lo, _mm256_slli_epi64(hi, 32));
    }
}

#[cold]
#[inline(never)]
fn accumulate_portable(acc: &mut [u64; 8], data: &[u8], secret: &[u8]) {
    accumulate_512_scalar(acc, data, secret);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn accumulate_avx2(acc: &mut [u64; 8], data: &[u8], secret: &[u8]) {
    accumulate_512_avx2(acc, data, secret);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
unsafe fn scramble_avx2_wrap(acc: &mut [u64; 8], secret: &[u8]) {
    scramble_avx2(acc, secret);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn do_accumulate(k: Kernel, acc: &mut [u64; 8], data: &[u8], secret: &[u8]) {
    match k {
        Kernel::Avx2 => unsafe { accumulate_avx2(acc, data, secret) },
        Kernel::Portable => accumulate_portable(acc, data, secret),
    }
}

#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
fn do_accumulate(_k: Kernel, acc: &mut [u64; 8], data: &[u8], secret: &[u8]) {
    accumulate_portable(acc, data, secret);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fn do_scramble(k: Kernel, acc: &mut [u64; 8], secret: &[u8]) {
    match k {
        Kernel::Avx2 => unsafe { scramble_avx2_wrap(acc, secret) },
        Kernel::Portable => scramble_scalar(acc, secret),
    }
}

#[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
fn do_scramble(_k: Kernel, acc: &mut [u64; 8], secret: &[u8]) {
    scramble_scalar(acc, secret);
}

fn blocks_avx2(acc: &mut [u64; 8], data: &[u8], k: Kernel) {
    debug_assert_eq!(data.len(), BLOCK_LEN);
    for stripe in 0..16 {
        do_accumulate(
            k,
            acc,
            &data[stripe * STRIPE_LEN..stripe * STRIPE_LEN + STRIPE_LEN],
            &DEFAULT_SECRET[stripe * SECRET_CONSUME_RATE..],
        );
    }
    do_scramble(k, acc, &DEFAULT_SECRET[DEFAULT_SECRET.len() - STRIPE_LEN..]);
}

#[inline]
fn merge_accs(acc: &[u64; 8], secret: &[u8], start: u64) -> u64 {
    let mut result = start;
    for i in 0..4 {
        let a0 = acc[2 * i];
        let a1 = acc[2 * i + 1];
        result = result.wrapping_add(mul128_fold64(
            a0 ^ read_u64(secret, 16 * i),
            a1 ^ read_u64(secret, 16 * i + 8),
        ));
    }
    avalanche(result)
}

/// Fixed-length incremental XXH3-64.
pub struct RowXxh3 {
    acc: [u64; 8],
    done: usize,
    len: usize,
    k: Kernel,
    slow: Option<xxhash_rust::xxh3::Xxh3>,
}

impl RowXxh3 {
    pub fn new(len: usize) -> Self {
        Self::with_kernel(len, select_kernel())
    }

    /// Construct with an explicit kernel (tests / forced portable runs).
    /// C079: an unavailable AVX2 request falls back to the portable kernel
    /// instead of executing unsupported instructions.
    pub fn with_kernel(len: usize, k: Kernel) -> Self {
        let k = match k {
            Kernel::Avx2 if !avx2_available() => Kernel::Portable,
            other => other,
        };
        if len <= MID_SIZE_MAX || k == Kernel::Portable {
            Self {
                acc: INITIAL_ACC,
                done: 0,
                len,
                k,
                slow: Some(xxhash_rust::xxh3::Xxh3::new()),
            }
        } else {
            Self {
                acc: INITIAL_ACC,
                done: 0,
                len,
                k,
                slow: None,
            }
        }
    }

    /// Expose kernel choice for startup logs/tests.
    pub fn kernel(&self) -> Kernel {
        self.k
    }

    /// `buf[..filled]` is ready; `filled` only increases. Blocks of 1,024 bytes
    /// are accumulated as soon as they are complete.
    pub fn advance(&mut self, buf: &[u8], filled: usize) {
        let filled = filled.min(self.len).min(buf.len());
        if let Some(h) = &mut self.slow {
            if filled > self.done {
                h.update(&buf[self.done..filled]);
                self.done = filled;
            }
            return;
        }
        let tail = (self.len - 1) / BLOCK_LEN * BLOCK_LEN;
        let end = (filled / BLOCK_LEN * BLOCK_LEN).min(tail);
        while self.done + BLOCK_LEN <= end {
            let s = self.done;
            blocks_avx2(&mut self.acc, &buf[s..s + BLOCK_LEN], self.k);
            self.done += BLOCK_LEN;
        }
    }

    pub fn finish(mut self, buf: &[u8]) -> u64 {
        if let Some(mut h) = self.slow.take() {
            let len = self.len.min(buf.len());
            if len > self.done {
                h.update(&buf[self.done..len]);
            }
            return h.digest();
        }
        self.advance(buf, self.len);
        // Partial stripes since the last full block (excludes the final 64 B).
        let rem = (self.len - 1 - self.done) / STRIPE_LEN;
        for i in 0..rem {
            let off = self.done + i * STRIPE_LEN;
            do_accumulate(
                self.k,
                &mut self.acc,
                &buf[off..off + STRIPE_LEN],
                &DEFAULT_SECRET[i * SECRET_CONSUME_RATE..],
            );
        }
        // Final 64 bytes use the last-accumulator secret offset (121).
        let last_off = self.len - STRIPE_LEN;
        let sec_off = DEFAULT_SECRET.len() - STRIPE_LEN - SECRET_LASTACC_START;
        do_accumulate(
            self.k,
            &mut self.acc,
            &buf[last_off..last_off + STRIPE_LEN],
            &DEFAULT_SECRET[sec_off..],
        );
        merge_accs(
            &self.acc,
            &DEFAULT_SECRET[SECRET_MERGEACCS_START..],
            (self.len as u64).wrapping_mul(PRIME64_1),
        )
    }
}

/// One-shot fixed-buffer hash used by write-path and RDMA whole-row checks.
pub fn xxh3_row(data: &[u8]) -> u64 {
    let mut r = RowXxh3::new(data.len());
    r.advance(data, data.len());
    r.finish(data)
}

/// xxh3-64 helpers for object body checksums.
pub fn xxh3_u64(data: &[u8]) -> u64 {
    xxh3_row(data)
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
