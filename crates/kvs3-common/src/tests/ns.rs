use super::*;
use serde_json::json;

#[test]
fn canonical_json_sorts_and_compacts() {
    let v = json!({"b": 1, "a": {"y": [2, 1], "x": "z"}, "c": null});
    assert_eq!(
        canonical_json(&v),
        r#"{"a":{"x":"z","y":[2,1]},"b":1,"c":null}"#
    );
    let nested = json!({"é": "中文", "a": true});
    assert_eq!(canonical_json(&nested), "{\"a\":true,\"é\":\"中文\"}");
}

#[test]
fn canonical_json_primitives() {
    assert_eq!(canonical_json(&json!(3)), "3");
    assert_eq!(canonical_json(&json!(true)), "true");
    assert_eq!(canonical_json(&json!("x")), "\"x\"");
    assert_eq!(canonical_json(&json!(null)), "null");
}

#[test]
fn ns_id_deterministic_and_sensitive() {
    let f1 = json!({"model_fp": "aaaa", "tokens_per_hash": 128, "groups": [{"g": 0}]});
    let f2 = json!({"groups": [{"g": 0}], "tokens_per_hash": 128, "model_fp": "aaaa"});
    assert_eq!(ns_id_from_fields(&f1), ns_id_from_fields(&f2));
    assert_eq!(ns_id_from_fields(&f1).len(), 16);
    let mut f3 = f1.clone();
    f3["model_fp"] = json!("bbbb");
    assert_ne!(ns_id_from_fields(&f1), ns_id_from_fields(&f3));
}

#[test]
fn sha256_hex_known() {
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn descriptor_creation_and_diff() {
    let fields = json!({"model_fp": "aa", "tokens_per_hash": 128});
    let d = Descriptor::new("ns", "inst", "2026-12-20T00:00:00Z", fields).unwrap();
    assert_eq!(d.fmt, 1);
    assert_eq!(d.fields_map().unwrap().len(), 2);
    assert_eq!(d.diff_fields(&d), Vec::<String>::new());

    let mut other = d.clone();
    other.fields["tokens_per_hash"] = json!(64);
    other.fields["extra"] = json!(true);
    assert_eq!(
        other.diff_fields(&d),
        vec!["extra".to_string(), "tokens_per_hash".to_string()]
    );
    assert!(matches!(
        Descriptor::new("ns", "i", "t", json!(1)),
        Err(NsError::NotObject)
    ));

    let bad = Descriptor {
        ns_id: "n".into(),
        fmt: 1,
        created_by: "i".into(),
        created_at: "t".into(),
        fields: json!(3),
        bucket: String::new(),
    };
    assert_eq!(bad.fields_map().unwrap_err(), NsError::NotObject);
    let d2 = Descriptor::new("ns", "i", "t", json!({"x": 1})).unwrap();
    assert!(bad.diff_fields(&d2).contains(&"fields".to_string()));
}

#[test]
fn descriptor_missing_field_is_mismatch() {
    let a = Descriptor::new("ns", "i", "t", json!({"model_fp": "a", "k": 1})).unwrap();
    let b = Descriptor::new("ns", "i", "t", json!({"model_fp": "a"})).unwrap();
    assert_eq!(a.diff_fields(&b), vec!["k".to_string()]);
}

#[test]
fn none_hash_fill_rules() {
    let mut a = Descriptor::new("ns", "i", "t", json!({"model_fp": "a"})).unwrap();
    let b = Descriptor::new(
        "ns",
        "i",
        "t",
        json!({"model_fp": "a", "none_hash_fp": "1234"}),
    )
    .unwrap();
    assert!(a.diff_fields(&b).is_empty());
    assert!(a.fill_none_hash("1234"));
    assert!(!a.fill_none_hash("9999"));
    assert!(a.diff_fields(&b).is_empty());
    let c = Descriptor::new(
        "ns",
        "i",
        "t",
        json!({"model_fp": "a", "none_hash_fp": "9999"}),
    )
    .unwrap();
    assert_eq!(a.diff_fields(&c), vec!["none_hash_fp".to_string()]);
    let mut empty = Descriptor::new("ns", "i", "t", json!({"none_hash_fp": ""})).unwrap();
    assert!(empty.fill_none_hash("abc"));
    let mut null = Descriptor::new("ns", "i", "t", json!({"none_hash_fp": null})).unwrap();
    assert!(null.fill_none_hash("abc"));
    let bad = Descriptor {
        ns_id: "n".into(),
        fmt: 1,
        created_by: "i".into(),
        created_at: "t".into(),
        fields: json!([]),
        bucket: String::new(),
    };
    let mut bad = bad;
    assert!(!bad.fill_none_hash("x"));
}

#[test]
fn none_hash_fp_does_not_change_ns_id() {
    let base = serde_json::json!({"model_fp": "aa", "weights_epoch": "static"});
    let mut with_fp = base.clone();
    with_fp["none_hash_fp"] = serde_json::json!("deadbeef");
    assert_eq!(ns_id_from_fields(&base), ns_id_from_fields(&with_fp));
}
