use super::*;

#[test]
fn defaults_and_validation() {
    let c = Config::default();
    assert_eq!(c.listen, "127.0.0.1:7070");
    assert_eq!(c.hw, 0.85);
    assert!(c.temp_bucket.is_none());
    assert_eq!(c.temp_ttl_s, 3600);
    assert_eq!(c.temp_grace_s, 60);
    assert_eq!(c.persist_interval_s, 30);
    assert_eq!(c.persist_full_interval_s, 300);
    assert_eq!(c.persist_interval_secs(), 30);
    assert_eq!(c.persist_full_interval_secs(), 300);
    assert!((c.w_avg() - 995_700_000.0).abs() < 2_000_000.0);
    assert!(c.validate().is_err());
    let c2 = Config {
        s3_endpoint: "http://x:9000".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        auth_token: Some("tok".into()),
        admin_token: Some("admin".into()),
        ..Default::default()
    };
    assert!(c2.validate().is_ok());
    let missing_admin = Config {
        admin_token: None,
        ..c2.clone()
    };
    assert!(missing_admin.validate().is_err());
    let same_tokens = Config {
        admin_token: Some("tok".into()),
        ..c2.clone()
    };
    assert!(same_tokens.validate().unwrap_err().contains("differ"));
    let insecure = Config {
        insecure: true,
        ..c2.clone()
    };
    assert!(insecure.validate().is_ok());
    let no_tok = Config {
        auth_token: None,
        ..c2.clone()
    };
    assert!(no_tok.validate().unwrap_err().contains("auth_token"));
    assert_eq!(c2.total_capacity_bytes(), 20 * 7_680_000_000_000);
    let c3 = Config {
        total_bytes: Some(100),
        w_avg_bytes_per_s: Some(5.0),
        ..c2.clone()
    };
    assert_eq!(c3.total_capacity_bytes(), 100);
    assert_eq!(c3.w_avg(), 5.0);
    let mut bad = c2.clone();
    bad.hw = 0.5;
    bad.lw = 0.6;
    assert!(bad.validate().unwrap_err().contains("lw <= hw"));
    bad = c2.clone();
    bad.ew = 1.2;
    assert!(bad.validate().is_err());
    bad = c2.clone();
    bad.link_bytes_per_s = 0;
    assert!(bad.validate().is_err());
    let parsed = Config::from_toml_str(
        "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\n",
    )
    .unwrap();
    assert_eq!(parsed.s3_endpoint, "http://x");
    assert_eq!(parsed.s3_timeout_ms, 10_000);
    assert_eq!(parsed.delta_log_capacity, 8_000);
    assert_eq!(parsed.delta_resync_max_keys, 100_000);
    assert_eq!(parsed.gc_max_tombstones_per_tick, 2000);
    assert_eq!(parsed.gc_max_purges_per_tick, 2000);
    assert_eq!(parsed.gc_delete_concurrency, 4);
    assert_eq!(parsed.gc_delete_batch_keys, 500);
    assert_eq!(parsed.s3_max_idle_conns, 16);
    assert_eq!(parsed.persist_interval_s, 30);
    assert_eq!(parsed.persist_full_interval_s, 300);
    assert!(parsed.temp_bucket.is_none());
    assert_eq!(parsed.temp_ttl_s, 3600);
    assert_eq!(parsed.temp_grace_s, 60);
    let custom = Config::from_toml_str(
            "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\ns3_timeout_ms=2500\ndelta_log_capacity=17\ns3_max_idle_conns=4\n",
        )
        .unwrap();
    assert_eq!(custom.s3_timeout_ms, 2500);
    assert_eq!(custom.delta_log_capacity, 17);
    assert_eq!(custom.s3_max_idle_conns, 4);
    // Persistence cadence overrides and 0-interval handling.
    let custom_persist = Config::from_toml_str(
            "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\npersist_interval_s=15\npersist_full_interval_s=600\n",
        )
        .unwrap();
    assert_eq!(custom_persist.persist_interval_s, 15);
    assert_eq!(custom_persist.persist_full_interval_s, 600);
    assert_eq!(custom_persist.persist_interval_secs(), 15);
    assert_eq!(custom_persist.persist_full_interval_secs(), 600);
    let zero_inc = Config {
        persist_interval_s: 0,
        ..c2.clone()
    };
    assert_eq!(zero_inc.persist_interval_secs(), 30);
    let zero_full = Config {
        persist_full_interval_s: 0,
        ..c2.clone()
    };
    assert_eq!(zero_full.persist_full_interval_secs(), 0);
    assert!(zero_full.validate().is_ok());
    // GC / delta resync bounds: 0 disables only delta_resync_max_keys.
    let mut lc = c2.clone();
    lc.delta_resync_max_keys = 0;
    assert!(lc.validate().is_ok());
    lc.delta_resync_max_keys = 1_000_000;
    assert!(lc.validate().is_ok());
    lc.delta_resync_max_keys = 1_000_001;
    assert!(lc.validate().is_err());
    let mut gc = c2.clone();
    gc.gc_max_tombstones_per_tick = 0;
    assert!(gc.validate().is_err());
    gc.gc_max_tombstones_per_tick = 1_000_001;
    assert!(gc.validate().is_err());
    gc.gc_max_tombstones_per_tick = 1;
    assert!(gc.validate().is_ok());
    gc.gc_max_purges_per_tick = 0;
    assert!(gc.validate().is_err());
    gc.gc_max_purges_per_tick = 1_000_001;
    assert!(gc.validate().is_err());
    gc.gc_max_purges_per_tick = 1_000_000;
    assert!(gc.validate().is_ok());
    gc.gc_delete_concurrency = 0;
    assert!(gc.validate().unwrap_err().contains("gc_delete_concurrency"));
    gc.gc_delete_concurrency = 17;
    assert!(gc.validate().is_err());
    gc.gc_delete_concurrency = 1;
    assert!(gc.validate().is_ok());
    gc.gc_delete_concurrency = 16;
    assert!(gc.validate().is_ok());
    gc.gc_delete_batch_keys = 99;
    assert!(gc.validate().unwrap_err().contains("gc_delete_batch_keys"));
    gc.gc_delete_batch_keys = 1001;
    assert!(gc.validate().is_err());
    gc.gc_delete_batch_keys = 100;
    assert!(gc.validate().is_ok());
    gc.gc_delete_batch_keys = 1000;
    assert!(gc.validate().is_ok());
    let custom_temp = Config::from_toml_str(
            "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\ntemp_bucket=\" temp-b \"\ntemp_ttl_s=60\ntemp_grace_s=0\n",
        )
        .unwrap();
    assert_eq!(custom_temp.temp_bucket.as_deref(), Some("temp-b"));
    assert_eq!(custom_temp.temp_ttl_s, 60);
    assert_eq!(custom_temp.temp_grace_s, 0);
    let blank_temp = Config::from_toml_str(
        "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\ntemp_bucket=\"  \"\n",
    )
    .unwrap();
    assert!(blank_temp.temp_bucket.is_none());
    let custom_gc = Config::from_toml_str(
            "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\ngc_delete_concurrency=2\ngc_delete_batch_keys=1000\n",
        )
        .unwrap();
    assert_eq!(custom_gc.gc_delete_concurrency, 2);
    assert_eq!(custom_gc.gc_delete_batch_keys, 1000);
    // Unknown keys are rejected (deny_unknown_fields).
    assert!(Config::from_toml_str(
        "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\nunknown_key=1\n"
    )
    .is_err());
    assert!(Config::from_toml_str("bad = [").is_err());
}

#[test]
fn c114_temp_grace_and_max_objects_bounds() {
    let base =
        "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\ninsecure=true\n";
    let ok60 = Config::from_toml_str(&format!("{base}temp_grace_s=60\n")).unwrap();
    assert!(ok60.validate().is_ok(), "temp_grace_s=60 accepted");
    let bad59 = Config::from_toml_str(&format!("{base}temp_grace_s=59\n")).unwrap();
    assert!(bad59
        .validate()
        .unwrap_err()
        .contains("temp_grace_s must be >= 60"));
    let ok_max = Config::from_toml_str(&format!("{base}[features]\nmax_objects=10000\n")).unwrap();
    assert!(ok_max.validate().is_ok());
    assert_eq!(ok_max.parsed_features.max_objects, 10_000);
    assert!(Config::from_toml_str(&format!("{base}[features]\nmax_objects=9999\n")).is_err());
    let default_docs = Config::default();
    assert_eq!(default_docs.temp_ttl_s, 3600);
    assert_eq!(default_docs.temp_grace_s, 60);
    assert_eq!(crate::features::Features::default().max_objects, 10_000_000);
}

#[test]
fn multi_bucket_config_fails_closed() {
    let cfg_toml = "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\ninsecure=true\n[features]\nbuckets=[{name=\"b\"},{name=\"b2\"}]\n";
    let cfg = Config::from_toml_str(cfg_toml).unwrap();
    let err = cfg.validate().unwrap_err();
    assert!(err.contains("more than one bucket"), "{err}");
    let single_other = "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\ninsecure=true\n[features]\nbuckets=[{name=\"other\"}]\n";
    let cfg2 = Config::from_toml_str(single_other).unwrap();
    assert!(cfg2
        .validate()
        .unwrap_err()
        .contains("must match s3_bucket"));
    let single_ok = "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\ninsecure=true\n[features]\nbuckets=[{name=\"b\"}]\n";
    assert!(Config::from_toml_str(single_ok).unwrap().validate().is_ok());
}

#[test]
fn features_and_new_validation() {
    let parsed = Config::from_toml_str(
            "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\n[features]\nsegment_v1_unsafe=true\nfoo=1\n",
        )
        .unwrap();
    assert!(parsed.parsed_features.segment_v1_unsafe);
    assert!(!parsed.parsed_features.legacy_epoch_import);
    assert_eq!(parsed.unknown_feature_warnings(), 1);
    assert!(Config::from_toml_str(
            "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\n[features]\nsegment_v1_unsafe=\"yes\"\n"
        )
        .is_err());
    let base = Config {
        s3_endpoint: "http://x".into(),
        s3_bucket: "b".into(),
        kvcat_meta_bucket: "m".into(),
        insecure: true,
        ..Default::default()
    };
    assert!(base.validate().is_ok());
    let mut bad = base.clone();
    bad.write_meter_source = "bogus".into();
    assert!(bad.validate().is_err());
    bad = base.clone();
    bad.verify_max_queue = 0;
    assert!(bad.validate().is_err());
    bad = base.clone();
    bad.hw = f64::NAN;
    assert!(bad.validate().is_err());
    bad = base.clone();
    bad.w_avg_bytes_per_s = Some(f64::INFINITY);
    assert!(bad.validate().is_err());
    bad = base;
    bad.dwpd_budget = f64::NAN;
    assert!(bad.validate().is_err());
}
