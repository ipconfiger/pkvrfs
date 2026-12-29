use super::*;
use serde_json::json;

#[test]
fn config_parse_defaults() {
    let cfg = EngineConfig::parse(r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"kv-tier1","catalog_url":"http://127.0.0.1:7070"}"#, 4096).unwrap();
    assert_eq!(cfg.io.threads, 10);
    assert_eq!(cfg.io.max_inflight_reads, 32);
    assert_eq!(cfg.io.max_inflight_puts, 3);
    assert_eq!(cfg.io.get_timeout_ms, 5000);
    assert_eq!(cfg.io.put_timeout_ms, 20000);
    assert_eq!(cfg.io.link_bytes_per_s, 11_500_000_000);
    assert_eq!(cfg.io.fleet_size, 1);
    assert_eq!(cfg.io.segment_max_chunks, 0);
    assert_eq!(cfg.io.segment_max_bytes, 268_435_456);
    assert_eq!(cfg.io.segment_gap_max_rows, 4);
    assert_eq!(IoCfg::default().segment_max_chunks, 0);
    assert_eq!(IoCfg::default().segment_max_bytes, 268_435_456);
    assert_eq!(IoCfg::default().segment_gap_max_rows, 4);
    // Explicit segment settings parse; segment_max_bytes=0 normalizes to
    // 256 MiB; segment_gap_max_rows=0 stays 0 (contiguous only).
    let cfg_seg = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","io":{"segment_max_chunks":8,"segment_max_bytes":0,"segment_gap_max_rows":0}}"#,
            64,
        )
        .unwrap();
    assert_eq!(cfg_seg.io.segment_max_chunks, 8);
    assert_eq!(cfg_seg.io.segment_max_bytes, 268_435_456);
    assert_eq!(cfg_seg.io.segment_gap_max_rows, 0);
    let cfg_seg2 = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","io":{"segment_max_chunks":1,"segment_max_bytes":1234,"segment_gap_max_rows":9}}"#,
            64,
        )
        .unwrap();
    assert_eq!(cfg_seg2.io.segment_max_chunks, 1);
    assert_eq!(cfg_seg2.io.segment_max_bytes, 1234);
    assert_eq!(cfg_seg2.io.segment_gap_max_rows, 9);
    assert_eq!(cfg.write_policy.static_rate_bytes_s, 125_000_000);
    assert_eq!(cfg.write_policy.max_pending_bytes, 0);
    assert!(cfg.write_policy.enforce_write_budget);
    assert_eq!(cfg.write_policy.claim_mode, "sync");
    assert_eq!(cfg.write_policy.durability, "durable");
    assert!(cfg.write_policy.temp_bucket.is_none());
    assert_eq!(
        cfg.write_policy.durability_by_class,
        default_durability_by_class()
    );
    assert_eq!(cfg.write_policy.durability_for_class("auto"), "temp");
    assert_eq!(cfg.write_policy.durability_for_class("session"), "temp");
    assert_eq!(cfg.write_policy.durability_for_class("shared"), "durable");
    assert_eq!(cfg.write_policy.durability_for_class("unknown"), "durable");
    assert_eq!(cfg.write_policy.durability_for_class(""), "durable");
    let def_wp = WritePolicyCfg::default();
    assert!(def_wp.enforce_write_budget);
    assert_eq!(def_wp.claim_mode, "sync");
    assert_eq!(def_wp.durability, "durable");
    assert_eq!(def_wp.durability_by_class, default_durability_by_class());
    assert!(def_wp.temp_bucket.is_none());
    assert_eq!(cfg.row_bytes, 4096);
    assert_eq!(cfg.tp_size, 1);
    assert_eq!(cfg.region, "us-east-1");
    assert_eq!(cfg.startup_probe, "warn");
    assert!(!cfg.rdma.enabled);
    assert!(cfg.rdma.put_enabled);
    assert_eq!(cfg.rdma.resolved_mode, TransportMode::Http);
    assert_eq!(cfg.rdma.mode.as_deref(), Some("http"));
    assert!(cfg.rdma.agent_name.is_none());
    assert_eq!(cfg.rdma.transfer_timeout_ms, 60_000);
    assert_eq!(cfg.rdma.release_margin_ms, 5_000);
    assert!(!cfg.rdma.require);
    assert!(cfg.rdma.adaptive_fallback);
    assert_eq!(cfg.rdma.decline_threshold, 5);
    assert_eq!(cfg.rdma.fallback_cooldown_ms, 30_000);
    let cfg_rdma_adaptive = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","rdma":{"adaptive_fallback":false,"decline_threshold":0,"fallback_cooldown_ms":0}}"#,
            64,
        )
        .unwrap();
    assert!(!cfg_rdma_adaptive.rdma.adaptive_fallback);
    assert_eq!(cfg_rdma_adaptive.rdma.decline_threshold, 0);
    assert_eq!(cfg_rdma_adaptive.rdma.fallback_cooldown_ms, 0);
    let cfg_rdma_adaptive2 = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","rdma":{"adaptive_fallback":true,"decline_threshold":7,"fallback_cooldown_ms":1234}}"#,
            64,
        )
        .unwrap();
    assert!(cfg_rdma_adaptive2.rdma.adaptive_fallback);
    assert_eq!(cfg_rdma_adaptive2.rdma.decline_threshold, 7);
    assert_eq!(cfg_rdma_adaptive2.rdma.fallback_cooldown_ms, 1234);
    let def_rdma = RdmaConfig::default();
    assert!(def_rdma.adaptive_fallback);
    assert_eq!(def_rdma.decline_threshold, 5);
    assert_eq!(def_rdma.fallback_cooldown_ms, 30_000);
    assert!(EngineConfig::parse("not json", 1).is_err());
    // RDMA config parse, defaults and validation.
    let cfg_rdma = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","rdma":{"enabled":true,"agent_name":"agent-1","transfer_timeout_ms":123,"release_margin_ms":7,"require":true}}"#,
            64,
        )
        .unwrap();
    assert!(cfg_rdma.rdma.enabled);
    assert_eq!(cfg_rdma.rdma.agent_name.as_deref(), Some("agent-1"));
    assert_eq!(cfg_rdma.rdma.transfer_timeout_ms, 123);
    assert_eq!(cfg_rdma.rdma.release_margin_ms, 7);
    assert!(cfg_rdma.rdma.require);
    for bad in [
        r#"{"rdma":{"transfer_timeout_ms":0}}"#,
        r#"{"rdma":{"agent_name":""}}"#,
        r#"{"rdma":{"agent_name":"a b\u0001"}}"#,
    ] {
        let base: Value = serde_json::from_str(bad).unwrap();
        let mut v = json!({"endpoints":["http://127.0.0.1:9100"],"bucket":"b1"});
        for (k, val) in base.as_object().unwrap() {
            v[k] = val.clone();
        }
        assert!(EngineConfig::parse(&v.to_string(), 64).is_err(), "{bad}");
    }
    let long_agent = "x".repeat(129);
    let v_bad = json!({"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","rdma":{"agent_name":long_agent}});
    assert!(EngineConfig::parse(&v_bad.to_string(), 64).is_err());
    let v_nonascii =
        json!({"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","rdma":{"agent_name":"中"}});
    assert!(EngineConfig::parse(&v_nonascii.to_string(), 64).is_err());
    // Legacy enabled/put_enabled mapping and explicit mode precedence.
    let mode_cfg = |rdma: Value| -> TransportMode {
        let v = json!({
            "endpoints": ["http://127.0.0.1:9100"],
            "bucket": "b1",
            "rdma": rdma,
        });
        EngineConfig::parse(&v.to_string(), 64)
            .unwrap()
            .rdma
            .resolved_mode
    };
    assert_eq!(mode_cfg(json!({})), TransportMode::Http);
    assert_eq!(mode_cfg(json!({"enabled": false})), TransportMode::Http);
    assert_eq!(
        mode_cfg(json!({"enabled": false, "put_enabled": true})),
        TransportMode::Http
    );
    assert_eq!(mode_cfg(json!({"enabled": true})), TransportMode::Rdma);
    assert_eq!(
        mode_cfg(json!({"enabled": true, "put_enabled": true})),
        TransportMode::Rdma
    );
    assert_eq!(
        mode_cfg(json!({"enabled": true, "put_enabled": false})),
        TransportMode::Get
    );
    assert_eq!(
        mode_cfg(json!({"mode": "http", "enabled": true, "put_enabled": true})),
        TransportMode::Http
    );
    assert_eq!(
        mode_cfg(json!({"mode": "get", "enabled": true, "put_enabled": true})),
        TransportMode::Get
    );
    assert_eq!(
        mode_cfg(json!({"mode": "rdma", "enabled": false, "put_enabled": false})),
        TransportMode::Rdma
    );
    assert_eq!(mode_cfg(json!({"mode": "ALL"})), TransportMode::Rdma);
    let all_cfg = EngineConfig::parse(
        r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","rdma":{"mode":"all"}}"#,
        64,
    )
    .unwrap();
    assert_eq!(all_cfg.rdma.mode.as_deref(), Some("rdma"));
    for bad in [
        json!("bogus"),
        json!(""),
        json!("on"),
        json!(5),
        json!(null),
    ] {
        let v = json!({
            "endpoints": ["http://127.0.0.1:9100"],
            "bucket": "b1",
            "rdma": {"mode": bad},
        });
        assert!(EngineConfig::parse(&v.to_string(), 64).is_err(), "{bad}");
    }
    assert_eq!(
        TransportMode::parse_config("GET").unwrap(),
        TransportMode::Get
    );
    assert_eq!(
        TransportMode::parse_env("off").unwrap(),
        TransportMode::Http
    );
    assert_eq!(TransportMode::parse_env("on").unwrap(), TransportMode::Rdma);
    assert!(TransportMode::parse_config("on").is_err());
    assert_eq!(TransportMode::Rdma.as_str(), "rdma");
    assert_eq!(TransportMode::Http.code(), 0);
    assert_eq!(TransportMode::Get.code(), 1);
    assert_eq!(TransportMode::Rdma.code(), 2);
    let none_mode = RdmaConfig::default();
    assert_eq!(none_mode.resolved_mode, TransportMode::Http);
    assert_eq!(none_mode.mode, None);
    let cfg2 = EngineConfig::parse(r#"{"row_bytes":8,"tp_size":4,"region":"eu-west-1","startup_probe":"fail","io":{"threads":2}}"#, 4096).unwrap();
    assert_eq!(cfg2.row_bytes, 8);
    assert_eq!(cfg2.tp_size, 4);
    assert_eq!(cfg2.io.threads, 2);
    assert_eq!(cfg2.region, "eu-west-1");
    assert_eq!(cfg2.startup_probe, "fail");
    assert_eq!(BreakerCfg::default().open_s, 30.0);
    // Write budget/claim mode parsing: explicit values and validation.
    let cfg_wp = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","write_policy":{"enforce_write_budget":false,"claim_mode":"advisory"}}"#,
            64,
        )
        .unwrap();
    assert!(!cfg_wp.write_policy.enforce_write_budget);
    assert_eq!(cfg_wp.write_policy.claim_mode, "advisory");
    let cfg_wp_sync = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","write_policy":{"enforce_write_budget":true,"claim_mode":"sync"}}"#,
            64,
        )
        .unwrap();
    assert!(cfg_wp_sync.write_policy.enforce_write_budget);
    assert_eq!(cfg_wp_sync.write_policy.claim_mode, "sync");
    for bad_mode in ["bogus", "", "SYNC", "advisory "] {
        let v = json!({
            "endpoints": ["http://127.0.0.1:9100"],
            "bucket": "b1",
            "write_policy": {"claim_mode": bad_mode},
        });
        let err = EngineConfig::parse(&v.to_string(), 64)
            .expect_err("invalid claim_mode must fail")
            .to_string();
        assert!(err.contains("claim_mode"), "{err}");
    }
    // Durability class validation and temp_bucket normalization.
    let cfg_temp = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","write_policy":{"durability":"temp","temp_bucket":"  temp-b  "}}"#,
            64,
        )
        .unwrap();
    assert_eq!(cfg_temp.write_policy.durability, "temp");
    assert_eq!(cfg_temp.write_policy.temp_bucket.as_deref(), Some("temp-b"));
    let cfg_blank_temp = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","write_policy":{"temp_bucket":"   "}}"#,
            64,
        )
        .unwrap();
    assert_eq!(cfg_blank_temp.write_policy.durability, "durable");
    assert!(cfg_blank_temp.write_policy.temp_bucket.is_none());
    for bad_dur in ["", "DURABLE", "Durable", "ephemeral", "durable "] {
        let v = json!({
            "endpoints": ["http://127.0.0.1:9100"],
            "bucket": "b1",
            "write_policy": {"durability": bad_dur},
        });
        let err = EngineConfig::parse(&v.to_string(), 64)
            .expect_err("invalid durability must fail")
            .to_string();
        assert!(err.contains("durability"), "{err}");
    }
    // durability_by_class: default map, explicit override, empty map
    // fallback, and validation of class keys/values.
    let cfg_map = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","write_policy":{"durability":"durable","durability_by_class":{"auto":"durable","shared":"temp"}}}"#,
            64,
        )
        .unwrap();
    assert_eq!(cfg_map.write_policy.durability_for_class("auto"), "durable");
    assert_eq!(cfg_map.write_policy.durability_for_class("shared"), "temp");
    assert_eq!(
        cfg_map.write_policy.durability_for_class("session"),
        "durable"
    );
    let cfg_empty_map = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","write_policy":{"durability":"temp","durability_by_class":{}}}"#,
            64,
        )
        .unwrap();
    assert!(cfg_empty_map.write_policy.durability_by_class.is_empty());
    assert_eq!(
        cfg_empty_map.write_policy.durability_for_class("auto"),
        "temp"
    );
    assert_eq!(
        cfg_empty_map.write_policy.durability_for_class("shared"),
        "temp"
    );
    for bad_class in ["other", "AUTO", "", "auto "] {
        let mut m = serde_json::Map::new();
        m.insert(bad_class.to_string(), json!("temp"));
        let v = json!({
            "endpoints": ["http://127.0.0.1:9100"],
            "bucket": "b1",
            "write_policy": {"durability_by_class": Value::Object(m)},
        });
        let err = EngineConfig::parse(&v.to_string(), 64)
            .expect_err("invalid durability_by_class key must fail")
            .to_string();
        assert!(err.contains("durability_by_class"), "{err}");
    }
    for bad_value in ["DURABLE", "TEMP", "ephemeral", ""] {
        let v = json!({
            "endpoints": ["http://127.0.0.1:9100"],
            "bucket": "b1",
            "write_policy": {"durability_by_class": {"auto": bad_value}},
        });
        let err = EngineConfig::parse(&v.to_string(), 64)
            .expect_err("invalid durability_by_class value must fail")
            .to_string();
        assert!(err.contains("durability_by_class"), "{err}");
    }
    for bad_type in [
        json!({"auto": true}),
        json!({"auto": 1}),
        json!([]),
        json!("auto=temp"),
    ] {
        let v = json!({
            "endpoints": ["http://127.0.0.1:9100"],
            "bucket": "b1",
            "write_policy": {"durability_by_class": bad_type},
        });
        assert!(EngineConfig::parse(&v.to_string(), 64).is_err());
    }
}

#[test]
fn ns_info_parse_and_epoch() {
    let mut ns =
        NsInfo::parse(r#"{"ns_id":"abc","fields":{"weights_epoch":"fenced","model_fp":"aa"}}"#)
            .unwrap();
    assert_eq!(ns.ns_id, "abc");
    assert_eq!(ns.none_hash_fp(), None);
    ns.set_none_hash_fp("ff");
    assert_eq!(ns.none_hash_fp().as_deref(), Some("ff"));
    let new_id = ns.recompute_for_epoch(3);
    assert_ne!(new_id, "abc");
    assert_eq!(ns.fields["weights_epoch"], json!("fenced:3"));
    let ns2 = NsInfo::parse(r#"{"ns_id":"x","fields":{}}"#).unwrap();
    assert_eq!(ns2.none_hash_fp(), None);
    assert_eq!(ns2.fields["none_hash_fp"], Value::Null);
    assert!(NsInfo::parse("{}").is_err());
    assert!(NsInfo::parse(r#"{"ns_id":"a"}"#).is_err());
    let mut ns3 = NsInfo {
        ns_id: "a".into(),
        fields: json!("not-object"),
    };
    assert_eq!(
        ns3.recompute_for_epoch(1),
        kvs3_common::ns::ns_id_from_fields(&json!("not-object"))
    );
    assert_eq!(ns3.none_hash_fp(), None);
}

// Environment override tests run in a child test process so setting the
// process-wide variable cannot race with other EngineConfig::parse tests.
const ENV_HELPER: &str = "transport_mode_env_child_helper";
const ENV_BAD_HELPER: &str = "transport_mode_env_child_invalid_helper";

#[test]
#[ignore]
fn transport_mode_env_child_helper() {
    let Ok(raw) = std::env::var("KVS3_TRANSPORT_MODE") else {
        // Helper invoked directly (e.g. --ignored): parent sets the env.
        return;
    };
    let cfg = EngineConfig::parse(
        r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","rdma":{"enabled":false}}"#,
        64,
    )
    .expect("parse with env override");
    let expected = match raw.to_ascii_lowercase().as_str() {
        "get" => TransportMode::Get,
        "rdma" | "all" | "on" => TransportMode::Rdma,
        "http" | "off" => TransportMode::Http,
        other => panic!("unexpected mode {other}"),
    };
    assert_eq!(cfg.rdma.resolved_mode, expected);
    assert_eq!(cfg.rdma.mode.as_deref(), Some(expected.as_str()));
}

#[test]
#[ignore]
fn transport_mode_env_child_invalid_helper() {
    if std::env::var("KVS3_TEST_EXPECT_ERR").is_err() {
        return;
    }
    let res = EngineConfig::parse(
        r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","rdma":{"mode":"http"}}"#,
        64,
    );
    let err = res.expect_err("invalid env mode must fail").to_string();
    assert!(err.contains("KVS3_TRANSPORT_MODE"), "{err}");
}

fn run_env_child(helper: &str, mode: &str, expect_err: bool) {
    let exe = std::env::current_exe().unwrap();
    let mut cmd = std::process::Command::new(exe);
    cmd.arg(helper)
        .arg("--ignored")
        .arg("--nocapture")
        .env("KVS3_TRANSPORT_MODE", mode);
    if expect_err {
        cmd.env("KVS3_TEST_EXPECT_ERR", "1");
    } else {
        cmd.env_remove("KVS3_TEST_EXPECT_ERR");
    }
    let output = cmd.output().expect("spawn child test");
    assert!(
        output.status.success(),
        "child {helper} mode={mode} failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn transport_mode_env_override_and_invalid_values() {
    for mode in ["get", "rdma", "all", "on", "off", "http"] {
        run_env_child(ENV_HELPER, mode, false);
    }
    for bad in ["bogus", "", "enable"] {
        run_env_child(ENV_BAD_HELPER, bad, true);
    }
}
