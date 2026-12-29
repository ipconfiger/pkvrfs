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
#[ignore]
fn profile_xxh3_and_mac_throughput() {
    use std::time::Instant;
    for mb in [4usize, 20] {
        let mut data = vec![0u8; mb * 1024 * 1024];
        for (i, b) in data.iter_mut().enumerate() {
            *b = (i * 31) as u8;
        }
        let iters = 8usize;
        let t0 = Instant::now();
        for _ in 0..iters {
            std::hint::black_box(xxh3_hex(&data));
        }
        let hash_ms = t0.elapsed().as_secs_f64() * 1000.0 / iters as f64;
        let gib_s = (data.len() as f64) / (hash_ms / 1000.0) / (1024.0 * 1024.0 * 1024.0);
        let key = kv_mac_key_from_secret(b"secret");
        let t1 = Instant::now();
        for _ in 0..iters {
            std::hint::black_box(kv_mac_hex_with_key(&key, "ns", "kid", "xxh"));
        }
        let mac_ms = t1.elapsed().as_secs_f64() * 1000.0 / iters as f64;
        println!(
            "PROFILE xxh3: size_mib={mb} xxh3_ms={hash_ms:.3} gib_s={gib_s:.2} mac_us={:.1}",
            mac_ms * 1000.0
        );
    }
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
    // Pre-derived key produces the identical MAC (avoids per-object SHA256).
    let derived = kv_mac_key_from_secret(b"key-one");
    let d = kv_mac_hex_with_key(&derived, "ns", "k", "xx");
    assert_eq!(a, d);
    let mut buf = [0u8; 64];
    kv_mac_hex_with_key_into(&derived, "ns", "k", "xx", &mut buf);
    assert_eq!(&buf[..], a.as_bytes());
    assert_ne!(derived, kv_mac_key_from_secret(b"key-two"));
}
