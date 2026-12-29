use super::*;
use crate::fuse16::FilterSnapshot;

fn sample() -> Snapshot {
    Snapshot {
        ns: "ns1".into(),
        seq: 7,
        keys: 3,
        built_at_ms: 99,
        filter: Some(FilterSnapshot {
            kind: "fuse16".into(),
            seed: 5,
            segment_length: 4,
            fingerprints: base64::engine::general_purpose::STANDARD.encode(
                (0..20u16)
                    .flat_map(|v| v.to_le_bytes())
                    .collect::<Vec<u8>>(),
            ),
        }),
    }
}

#[test]
fn binary_roundtrip_and_json_compat() {
    let s = sample();
    let bin = encode_snapshot_binary(&s).unwrap();
    let d = decode_snapshot_bytes(&bin).unwrap();
    assert_eq!(d.ns, "ns1");
    assert_eq!(d.seq, 7);
    let fps: Vec<u16> = (0..20).collect();
    assert_eq!(d.filter.clone().unwrap().3, fps);
    let d2 = decode_snapshot_bytes(&serde_json::to_vec(&s).unwrap()).unwrap();
    assert_eq!(d2.filter.unwrap().3, fps);
    // Raw-parts encoder produces the same payload as the Snapshot encoder.
    let f = Fuse16::from_raw(5, 4, fps.clone()).unwrap();
    let bin_parts = encode_snapshot_binary_parts("ns1", 7, 3, 99, Some(&f)).unwrap();
    assert_eq!(bin_parts, bin);
    assert_eq!(d.into_filter().unwrap().unwrap().fingerprints, fps);
    assert!(decode_snapshot_bytes(b"KVS3SNP2").is_err());
    assert!(decode_snapshot_bytes(b"{}").is_err());
}
