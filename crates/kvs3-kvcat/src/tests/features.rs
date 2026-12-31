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

#[test]
fn c263_lease_default_warn_with_rollback_override() {
    assert_eq!(Features::default().lease, "warn");
    let spec = SPECS.iter().find(|s| s.name == "lease").unwrap();
    assert_eq!(spec.default, "warn");
    let empty = toml::Table::new();
    let (f, warnings) = parse(&empty).unwrap();
    assert_eq!(f.lease, "warn");
    assert!(warnings.is_empty());
    let mut off = toml::Table::new();
    off.insert("lease".into(), toml::Value::String("off".into()));
    let (f_off, _) = parse(&off).unwrap();
    assert_eq!(f_off.lease, "off", "rollback-safe override must work");
    // Unknown enum value falls back to the current default and counts as clamped.
    let mut unknown = toml::Table::new();
    unknown.insert("lease".into(), toml::Value::String("future".into()));
    let (f_future, warnings) = parse(&unknown).unwrap();
    assert_eq!(f_future.lease, "warn");
    assert!(!warnings.is_empty());
    let cfg = crate::config::Config::from_toml_str("[features]\nlease = \"future\"\n").unwrap();
    assert!(!cfg.feature_warnings.is_empty());
    let state = crate::state::KvcatState::new(cfg, None);
    assert!(state
        .prometheus_metrics()
        .contains("kvs3_kvcat_config_clamped_total 1"));
    // EN-22 log_level is part of the kvcat feature registry and is parsed.
    assert_eq!(Features::default().log_level, "info");
    let mut lv = toml::Table::new();
    lv.insert("log_level".into(), toml::Value::String("error".into()));
    let (f_lv, w_lv) = parse(&lv).unwrap();
    assert_eq!(f_lv.log_level, "error");
    assert!(w_lv.is_empty());
    let mut bad_lv = toml::Table::new();
    bad_lv.insert("log_level".into(), toml::Value::String("loud".into()));
    let (f_bad, w_bad) = parse(&bad_lv).unwrap();
    assert_eq!(f_bad.log_level, "info");
    assert!(!w_bad.is_empty());
    // DP-06 endpoint_health feature registry: introduced default observe.
    assert_eq!(Features::default().endpoint_health, "observe");
    let ep_spec = SPECS.iter().find(|s| s.name == "endpoint_health").unwrap();
    assert_eq!(ep_spec.default, "observe");
    let mut ep = toml::Table::new();
    ep.insert("endpoint_health".into(), toml::Value::String("on".into()));
    let (f_ep, _) = parse(&ep).unwrap();
    assert_eq!(f_ep.endpoint_health, "on");
    let mut ep_off = toml::Table::new();
    ep_off.insert("endpoint_health".into(), toml::Value::String("off".into()));
    let (f_ep_off, _) = parse(&ep_off).unwrap();
    assert_eq!(f_ep_off.endpoint_health, "off");
}
