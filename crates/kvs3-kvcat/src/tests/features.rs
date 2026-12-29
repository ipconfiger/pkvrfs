use super::*;

#[test]
fn parse_known_unknown_and_wrong_type() {
    let mut t = toml::Table::new();
    t.insert("segment_v1_unsafe".into(), toml::Value::Boolean(true));
    t.insert("foo".into(), toml::Value::Integer(1));
    let (f, warnings) = parse(&t).unwrap();
    assert!(f.segment_v1_unsafe);
    assert!(!f.legacy_epoch_import);
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("foo"));
    let mut bad = toml::Table::new();
    bad.insert(
        "segment_v1_unsafe".into(),
        toml::Value::String("yes".into()),
    );
    assert!(parse(&bad).is_err());
    assert!(specs_json().contains("segment_v1_unsafe"));
    assert!(specs_json().contains("legacy_epoch_import"));
}
