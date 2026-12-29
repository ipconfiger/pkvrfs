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
