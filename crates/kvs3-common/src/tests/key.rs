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
    let bad_group = format!("{}-gx", "ab".repeat(32));
    assert!(matches!(
        parse_key_id(&bad_group),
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
fn segment_key_format_and_parse() {
    let h = hash(0xab);
    let key =
        segment_object_key("ns1", &h, 1_700_000_000_000, "0123456789abcdef", "job-7", 3).unwrap();
    let hx = hex::encode(&h);
    assert_eq!(
        key,
        format!(
            "seg/ns1/{}/{}/1700000000000-0123456789abcdef-job-7-3.seg",
            &hx[0..2],
            &hx[2..4]
        )
    );
    assert_eq!(seg_prefix("ns1"), "seg/ns1/");
    let p = parse_segment_object_key(&key).unwrap();
    assert_eq!(p.ns, "ns1");
    assert_eq!(p.h01, hx[0..2]);
    assert_eq!(p.h23, hx[2..4]);
    assert_eq!(p.ts_ms, 1_700_000_000_000);
    assert_eq!(p.inst16, "0123456789abcdef");
    assert_eq!(p.job_id, "job-7");
    assert_eq!(p.n, 3);
    // Unparseable timestamp or missing suffix rejected.
    assert!(parse_segment_object_key("seg/ns1/aa/bb/notms-inst-job-0.seg").is_err());
    assert!(parse_segment_object_key("seg/ns1/aa/bb/1234-inst-job-0.bin").is_err());
    assert!(parse_segment_object_key("kv/ns1/aa/bb/x.seg").is_err());
    assert!(segment_object_key("ns1", &h, 1, "bad-inst", "job", 0).is_err());
    assert!(segment_object_key("ns1", &h, 1, "inst", "job/1", 0).is_err());
}

#[test]
fn different_groups_different_objects() {
    let h = hash(1);
    assert_ne!(
        object_key("nsx", &h, 0).unwrap(),
        object_key("nsx", &h, 1).unwrap()
    );
}

#[test]
fn c074_canonical_key_id_and_ns_id_types() {
    let h = hash(7);
    let good = key_id(&h, 42).unwrap();
    let kid = KeyId::parse_kid(&good).unwrap();
    assert_eq!(kid.to_kid(), good);
    let offload = OffloadKey {
        block_hash: h.clone(),
        group_idx: 42,
    }
    .to_bytes();
    assert_eq!(KeyId::from_offload(&offload).unwrap(), kid);
    assert_eq!(kid.as_bytes().len(), 36);
    assert!(KeyId::from_offload(&offload[..35]).is_err());
    assert!(KeyId::from_offload(&[0u8; 37]).is_err());
    // Non-canonical forms are rejected: uppercase hex, short hash, leading
    // zero group, plus sign, empty group.
    let up = format!("{}-g1", "AB".repeat(32));
    let lead = format!("{}-g01", "ab".repeat(32));
    let plus = format!("{}-g+1", "ab".repeat(32));
    let short = "ab-g1";
    let empty_group = format!("{}-g", "ab".repeat(32));
    for bad in [&up, &lead, &plus, &empty_group] {
        assert!(parse_key_id(bad).is_err(), "{bad}");
        assert!(KeyId::parse_kid(bad).is_err(), "{bad}");
    }
    assert!(parse_key_id(short).is_err());
    assert!(validate_key_id(short).is_err());
    assert!(validate_key_id("AB-g1").is_err());
    // Namespace ids are strict 16 lowercase hex chars.
    let ns = NsId::parse("3f9a000000000000").unwrap();
    assert_eq!(ns.to_hex(), "3f9a000000000000");
    assert_eq!(ns.as_bytes().len(), 8);
    assert!(NsId::parse("3F9A000000000000").is_err());
    assert!(NsId::parse("3f9a").is_err());
    assert!(NsId::parse("3f9a00000000000").is_err());
    // Malformed key strings never panic.
    for s in ["", "-g0", "-g", "g0", "x".repeat(100).as_str(), &up] {
        let _ = parse_key_id(s);
    }
}

#[test]
fn c076_describe_key_matches_registry_epoch_and_v1_frozen() {
    use crate::key::describe_key;
    assert_eq!(describe_key("_epoch/kv-tier1.json"), Some("epoch"));
    assert_eq!(describe_key("kvcat-meta/_epoch.json"), Some("epoch-legacy"));
    assert_eq!(
        describe_key("kvcat-meta/kv-x/abc/v1-frozen/ns/state-latest.zst"),
        Some("v1-frozen")
    );
    assert_eq!(
        describe_key("kvcat-meta/kv-x/abc/state-latest.zst"),
        Some("meta-state-v1")
    );
    assert_eq!(
        describe_key("kvcat-meta/kv-x/abc/snap-latest"),
        Some("meta-snap-v1")
    );
    assert_eq!(
        describe_key("kvcat-meta/kv-x/abc/v2/state-latest.zst"),
        Some("meta-v2-state")
    );
    assert_eq!(
        describe_key("kvcat-meta/kv-x/abc/v2/snap-latest"),
        Some("meta-v2-snap")
    );
    assert_eq!(
        describe_key("kvcat-meta/kv-x/abc/wal/7.zst"),
        Some("meta-wal-v1")
    );
    assert_eq!(
        describe_key("kvcat-meta/kv-x/_probe/0123456789abcdef"),
        Some("meta-probe")
    );
    assert_eq!(describe_key("kvcat-meta/kv-x/LEASE"), Some("lease"));
    assert_eq!(describe_key("kvcat-meta/kv-x/RULES"), Some("rules"));
    // Negative/non-registry cases.
    assert_eq!(describe_key("_epoch/kv-tier1.txt"), None);
    assert_eq!(describe_key("_epoch/sub/kv-tier1.json"), None);
    assert_eq!(describe_key("kvcat-meta/other/_epoch.json"), None);
    assert_eq!(describe_key("some_epoch.json"), None);
    assert_eq!(describe_key("kvcat-meta/kv-x/_epoch/foo.json"), None);
    assert_eq!(describe_key("unrelated/key"), None);
}

#[test]
fn c077_deletable_seg_key_rejects_non_canonical_segment_keys() {
    use crate::key::{deletable_seg_key, segment_object_key};
    let h = [0xab, 0xcd];
    let canon =
        segment_object_key("ns", &h, 1_700_000_000_000, "0123456789abcdef", "job-5", 3).unwrap();
    assert!(deletable_seg_key("ns", &canon).is_ok());
    for bad in [
        "seg/ns/AB/CD/1699999999999-0123456789abcdef-job-5-3.seg",
        "seg/ns/ab/cd/0001-0123456789abcdef-job-5-3.seg",
        "seg/ns/ab/cd/+1-0123456789abcdef-job-5-3.seg",
        "seg/ns/ab/cd/1-0123456789abcdef-job-5-03.seg",
        "seg/ns/ab/cd/1-0123456789abcdef-job-5-+3.seg",
        "seg/other/ab/cd/1-0123456789abcdef-job-5-3.seg",
        "seg/ns/ab/cd/../1-0123456789abcdef-job-5-3.seg",
    ] {
        assert!(
            deletable_seg_key("ns", bad).is_err(),
            "non-canonical key accepted: {bad}"
        );
    }
    // Valid namespace/hash canonical input still works.
    let h2 = [0x01, 0x02];
    let canon2 = segment_object_key("ns2", &h2, 5, "inst", "j", 0).unwrap();
    assert_eq!(deletable_seg_key("ns2", &canon2).unwrap().as_str(), canon2);
}

#[test]
fn c077_cp01_constructors_only_approve_canonical_keys() {
    use crate::key::{deletable_meta_key, deletable_probe_key, deletable_row_key, object_key};
    let h = [0x12u8; 32];
    let row = object_key("ns1", &h, 5).unwrap();
    assert_eq!(deletable_row_key("ns1", &row).unwrap().as_str(), row);
    assert!(deletable_row_key("ns1", &row.replace("-g5", "-g05")).is_err());
    assert!(deletable_row_key("ns1", &row.to_uppercase()).is_err());
    assert!(deletable_row_key("ns2", &row).is_err());
    let bucket = "kv-test";
    for key in [
        format!("kvcat-meta/{bucket}/abc/state-latest.zst"),
        format!("kvcat-meta/{bucket}/abc/snap-latest"),
        format!("kvcat-meta/{bucket}/abc/wal/7.zst"),
        format!("kvcat-meta/{bucket}/v1-frozen/abc/state-latest.zst"),
    ] {
        assert_eq!(
            deletable_meta_key(bucket, "abc", &key).unwrap().as_str(),
            key
        );
    }
    assert!(deletable_meta_key(bucket, "abc", &format!("kvcat-meta/{bucket}/abc/../x")).is_err());
    assert!(deletable_meta_key(
        bucket,
        "abc",
        &format!("kvcat-meta/{bucket}/other/snap-latest")
    )
    .is_err());
    let p = deletable_probe_key(bucket, 0x2a);
    assert_eq!(
        p.as_str(),
        format!("kvcat-meta/{bucket}/_probe/000000000000002a")
    );
}
