use super::*;
use serde_json::json;

#[test]
fn config_parse_defaults() {
    let cfg = EngineConfig::parse(r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"kv-tier1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"}}"#, 4096).unwrap();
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
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"kv-b1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"},"io":{"segment_max_chunks":8,"segment_max_bytes":0,"segment_gap_max_rows":0}}"#,
            64,
        )
        .unwrap();
    assert_eq!(cfg_seg.io.segment_max_chunks, 8);
    assert_eq!(cfg_seg.io.segment_max_bytes, 268_435_456);
    assert_eq!(cfg_seg.io.segment_gap_max_rows, 0);
    let cfg_seg2 = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"kv-b1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"},"io":{"segment_max_chunks":1,"segment_max_bytes":1234,"segment_gap_max_rows":9}}"#,
            64,
        )
        .unwrap();
    assert_eq!(cfg_seg2.io.segment_max_chunks, 1);
    assert_eq!(cfg_seg2.io.segment_max_bytes, 1234);
    assert_eq!(cfg_seg2.io.segment_gap_max_rows, 9);
    assert_eq!(cfg.write_policy.static_rate_bytes_s, 125_000_000);
    assert_eq!(cfg.write_policy.max_pending_bytes, 8_589_934_592);
    assert!(cfg.write_policy.enforce_write_budget);
    assert_eq!(cfg.write_policy.claim_mode, "sync");
    assert_eq!(cfg.write_policy.durability, "durable");
    assert!(cfg.write_policy.temp_bucket.is_none());
    assert_eq!(
        cfg.write_policy.durability_by_class,
        default_durability_by_class()
    );
    assert_eq!(cfg.write_policy.durability_for_class("auto"), "durable");
    assert_eq!(cfg.write_policy.durability_for_class("session"), "durable");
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
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"kv-b1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"},"rdma":{"adaptive_fallback":false,"decline_threshold":0,"fallback_cooldown_ms":0}}"#,
            64,
        )
        .unwrap();
    assert!(!cfg_rdma_adaptive.rdma.adaptive_fallback);
    assert_eq!(cfg_rdma_adaptive.rdma.decline_threshold, 0);
    assert_eq!(cfg_rdma_adaptive.rdma.fallback_cooldown_ms, 0);
    let cfg_rdma_adaptive2 = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"kv-b1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"},"rdma":{"adaptive_fallback":true,"decline_threshold":7,"fallback_cooldown_ms":1234}}"#,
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
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"kv-b1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"},"rdma":{"enabled":true,"agent_name":"agent-1","transfer_timeout_ms":123,"release_margin_ms":7,"require":true}}"#,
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
        let mut v = json!({"endpoints":["http://127.0.0.1:9100"],"bucket":"kv-b1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"}});
        for (k, val) in base.as_object().unwrap() {
            v[k] = val.clone();
        }
        assert!(EngineConfig::parse(&v.to_string(), 64).is_err(), "{bad}");
    }
    let long_agent = "x".repeat(129);
    let v_bad = json!({"endpoints":["http://127.0.0.1:9100"],"bucket":"kv-b1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"},"rdma":{"agent_name":long_agent}});
    assert!(EngineConfig::parse(&v_bad.to_string(), 64).is_err());
    let v_nonascii = json!({"endpoints":["http://127.0.0.1:9100"],"bucket":"kv-b1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"},"rdma":{"agent_name":"中"}});
    assert!(EngineConfig::parse(&v_nonascii.to_string(), 64).is_err());
    // Legacy enabled/put_enabled mapping and explicit mode precedence.
    let mode_cfg = |rdma: Value| -> TransportMode {
        let v = json!({
            "endpoints": ["http://127.0.0.1:9100"],
            "bucket": "kv-b1", "catalog_url": "http://127.0.0.1:7070", "namespace": {"model_fp": "aaaaaaaaaaaaaaaa", "hash_algo": "sha256_cbor", "weights_epoch": "static"},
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
        r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"kv-b1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"},"rdma":{"mode":"all"}}"#,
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
            "bucket": "kv-b1", "catalog_url": "http://127.0.0.1:7070", "namespace": {"model_fp": "aaaaaaaaaaaaaaaa", "hash_algo": "sha256_cbor", "weights_epoch": "static"},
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
    let cfg2 = EngineConfig::parse(r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"kv-b1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"},"row_bytes":8,"tp_size":4,"region":"eu-west-1","startup_probe":"fail","io":{"threads":2}}"#, 4096).unwrap();
    assert_eq!(cfg2.row_bytes, 8);
    assert_eq!(cfg2.tp_size, 4);
    assert_eq!(cfg2.io.threads, 2);
    assert_eq!(cfg2.region, "eu-west-1");
    assert_eq!(cfg2.startup_probe, "fail");
    assert_eq!(BreakerCfg::default().open_s, 30.0);
    // Write budget/claim mode parsing: explicit values and validation.
    let cfg_wp = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"kv-b1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"},"write_policy":{"enforce_write_budget":false,"claim_mode":"advisory"}}"#,
            64,
        )
        .unwrap();
    assert!(!cfg_wp.write_policy.enforce_write_budget);
    assert_eq!(cfg_wp.write_policy.claim_mode, "advisory");
    let cfg_wp_sync = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"kv-b1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"},"write_policy":{"enforce_write_budget":true,"claim_mode":"sync"}}"#,
            64,
        )
        .unwrap();
    assert!(cfg_wp_sync.write_policy.enforce_write_budget);
    assert_eq!(cfg_wp_sync.write_policy.claim_mode, "sync");
    for bad_mode in ["bogus", "", "SYNC", "advisory "] {
        let v = json!({
            "endpoints": ["http://127.0.0.1:9100"],
            "bucket": "kv-b1", "catalog_url": "http://127.0.0.1:7070", "namespace": {"model_fp": "aaaaaaaaaaaaaaaa", "hash_algo": "sha256_cbor", "weights_epoch": "static"},
            "write_policy": {"claim_mode": bad_mode},
        });
        let err = EngineConfig::parse(&v.to_string(), 64)
            .expect_err("invalid claim_mode must fail")
            .to_string();
        assert!(err.contains("claim_mode"), "{err}");
    }
    // Durability class validation and temp_bucket normalization.
    let cfg_temp = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"kv-b1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"},"write_policy":{"durability":"temp","temp_bucket":"  temp-b  "}}"#,
            64,
        )
        .unwrap();
    assert_eq!(cfg_temp.write_policy.durability, "temp");
    assert_eq!(cfg_temp.write_policy.temp_bucket.as_deref(), Some("temp-b"));
    let cfg_blank_temp = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"kv-b1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"},"write_policy":{"temp_bucket":"   "}}"#,
            64,
        )
        .unwrap();
    assert_eq!(cfg_blank_temp.write_policy.durability, "durable");
    assert!(cfg_blank_temp.write_policy.temp_bucket.is_none());
    for bad_dur in ["", "DURABLE", "Durable", "ephemeral", "durable "] {
        let v = json!({
            "endpoints": ["http://127.0.0.1:9100"],
            "bucket": "kv-b1", "catalog_url": "http://127.0.0.1:7070", "namespace": {"model_fp": "aaaaaaaaaaaaaaaa", "hash_algo": "sha256_cbor", "weights_epoch": "static"},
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
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"kv-b1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"},"write_policy":{"durability":"durable","durability_by_class":{"auto":"durable","shared":"temp"}}}"#,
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
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"kv-b1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"},"write_policy":{"durability":"temp","durability_by_class":{}}}"#,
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
            "bucket": "kv-b1", "catalog_url": "http://127.0.0.1:7070", "namespace": {"model_fp": "aaaaaaaaaaaaaaaa", "hash_algo": "sha256_cbor", "weights_epoch": "static"},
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
            "bucket": "kv-b1", "catalog_url": "http://127.0.0.1:7070", "namespace": {"model_fp": "aaaaaaaaaaaaaaaa", "hash_algo": "sha256_cbor", "weights_epoch": "static"},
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
            "bucket": "kv-b1", "catalog_url": "http://127.0.0.1:7070", "namespace": {"model_fp": "aaaaaaaaaaaaaaaa", "hash_algo": "sha256_cbor", "weights_epoch": "static"},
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
        r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"kv-b1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"},"rdma":{"enabled":false}}"#,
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
        r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"kv-b1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"},"rdma":{"mode":"http"}}"#,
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

fn valid_c165_value() -> Value {
    json!({
        "endpoints": ["http://127.0.0.1:9100"],
        "bucket": "kv-bucket",
        "catalog_url": "http://127.0.0.1:7070",
        "namespace": {
            "model_fp": "aaaaaaaaaaaaaaaa",
            "hash_algo": "sha256_cbor",
            "weights_epoch": "static"
        },
        "io": {"threads": 2},
        "breaker": {"p99_s": 2.0, "open_s": 30.0},
        "write_policy": {"static_rate_bytes_s": 1000},
        "read_policy": {"prefill_cost": {"a_s_per_tok": 0.0, "b_s_per_tok2": 0.0}}
    })
}

#[test]
fn c165_strict_parse_rejects_python_rejected_configs() {
    let good = valid_c165_value();
    assert!(EngineConfig::parse(&good.to_string(), 4096).is_ok());
    let mut cases: Vec<(String, Value)> = Vec::new();

    // Unknown top-level keys.
    for k in [
        "bogus",
        "foo",
        "typee",
        "backpressur",
        "trust_client_hint",
        "gateway_hmac",
        "allow_hybrids",
        "endpoint",
        "catalog",
        "namespaces",
        "model_fp",
        "max_pending",
        "extra",
        "unknown",
        "x",
        "y",
        "zz",
        "prefetch",
        "log",
        "worker",
    ] {
        let mut v = good.clone();
        v[k] = json!(1);
        cases.push((format!("unknown top {k}"), v));
    }
    // Unknown nested keys.
    for (section, key) in [
        ("io", "bogus"),
        ("io", "max_inflight"),
        ("io", "segment_gap"),
        ("breaker", "bogus"),
        ("breaker", "p99"),
        ("read_policy", "bogus"),
        ("read_policy", "prefetch"),
        ("write_policy", "bogus"),
        ("write_policy", "durability_map"),
        ("rdma", "bogus"),
        ("rdma", "timeout"),
        ("namespace", "bogus"),
        ("namespace", "none_hash_fp"),
    ] {
        let mut v = good.clone();
        v[section][key] = json!(1);
        cases.push((format!("unknown {section}.{key}"), v));
    }
    for key in ["bogus", "a_s_per_tok_x"] {
        let mut v = good.clone();
        v["read_policy"]["prefill_cost"][key] = json!(1);
        cases.push((format!("unknown prefill {key}"), v));
    }
    for key in ["bogus", "high"] {
        let mut v = good.clone();
        v["backpressure"] = json!({
            "backpressure_cls": "EMABackpressureDetector",
            "policy_cls": "ThrottledDropPolicy",
            "high_water_s": 1.0,
            "low_water_s": 0.5,
            key: 1
        });
        // For key == "high" this inserts an unknown key but required ones stay.
        if key == "high" {
            v["backpressure"]["bogus"] = json!(1);
        }
        cases.push((format!("bad backpressure key {key}"), v));
    }
    // Backpressure required/invalid fields.
    for bp in [
        json!({"backpressure_cls":"EMABackpressureDetector"}),
        json!({"backpressure_cls":"wrong","policy_cls":"ThrottledDropPolicy","high_water_s":1.0,"low_water_s":0.5}),
        json!({"backpressure_cls":"EMABackpressureDetector","policy_cls":"wrong","high_water_s":1.0,"low_water_s":0.5}),
        json!({"backpressure_cls":"EMABackpressureDetector","policy_cls":"ThrottledDropPolicy","high_water_s":0.0,"low_water_s":0.0}),
        json!({"backpressure_cls":"EMABackpressureDetector","policy_cls":"ThrottledDropPolicy","high_water_s":0.5,"low_water_s":1.0}),
        json!({"backpressure_cls":"EMABackpressureDetector","policy_cls":"ThrottledDropPolicy","high_water_s":1.0,"low_water_s":0.5,"failure_threshold":0}),
    ] {
        let mut v = good.clone();
        v["backpressure"] = bp;
        cases.push(("bad backpressure".into(), v));
    }
    // Top-level enum/string/required fields.
    for (path, val) in [
        ("type", json!("Other")),
        ("module_path", json!("x")),
        ("locality", json!("MIDDLE")),
        ("access_mode", json!("bogus")),
        ("trust_client_hints", json!("bogus")),
        ("gateway_hmac_key_file", json!("")),
        ("region", json!("")),
        ("startup_probe", json!("bogus")),
        ("bucket", json!("")),
        ("bucket", json!("Bad_Bucket")),
        ("bucket", json!("ab")),
        ("catalog_meta_bucket", json!("")),
        ("catalog_url", json!("")),
        ("catalog_url", json!("http://host")),
        ("catalog_url", json!("http://host:abc")),
        ("endpoints", json!([])),
        ("endpoints", json!(["https://h:1"])),
        ("endpoints", json!(["http://h/path"])),
        ("credentials_file", json!("")),
        ("mac_key_file", json!("")),
        ("catalog_token_file", json!("")),
    ] {
        let mut v = good.clone();
        v[path] = val.clone();
        cases.push((format!("bad {path}={val}"), v));
    }
    // Missing required top-level fields.
    for path in ["endpoints", "bucket", "catalog_url", "namespace"] {
        let mut v = good.clone();
        v.as_object_mut().unwrap().remove(path);
        cases.push((format!("missing {path}"), v));
    }
    // Namespace validation.
    for (k, val) in [
        ("model_fp", json!("")),
        ("hash_algo", json!("sha1")),
        ("weights_epoch", json!("weird")),
        ("weights_version_file", json!("")),
    ] {
        let mut v = good.clone();
        v["namespace"][k] = val;
        cases.push((format!("bad namespace.{k}"), v));
    }
    // io zero-replacement removal / ranges.
    for (k, vals) in [
        ("threads", vec![json!(0), json!(65)]),
        ("connections", vec![json!(0), json!(4097)]),
        ("max_inflight_reads", vec![json!(0), json!(257)]),
        ("max_inflight_puts", vec![json!(0)]),
        ("get_timeout_ms", vec![json!(0), json!(99), json!(60001)]),
        ("put_timeout_ms", vec![json!(0), json!(99), json!(120001)]),
        ("link_bytes_per_s", vec![json!(0)]),
        ("fleet_size", vec![json!(0)]),
        ("cpu_list", vec![json!(""), json!("bogus"), json!("0")]),
    ] {
        for val in vals {
            let mut v = good.clone();
            v["io"][k] = val.clone();
            cases.push((format!("bad io.{k}={val}"), v));
        }
    }
    // breaker ranges.
    for (k, vals) in [
        ("error_rate", vec![json!(-0.1), json!(1.1)]),
        ("p99_s", vec![json!(0.0), json!(-1.0)]),
        ("open_s", vec![json!(0.0), json!(-1.0)]),
    ] {
        for val in vals {
            let mut v = good.clone();
            v["breaker"][k] = val.clone();
            cases.push((format!("bad breaker.{k}={val}"), v));
        }
    }
    // read_policy ranges / required / prefetch_window.
    for (k, vals) in [
        ("mode", vec![json!("bogus")]),
        ("gamma", vec![json!(0.79)]),
        ("deadline_beta", vec![json!(0.0)]),
        ("deadline_floor_ms", vec![json!(30001)]),
        ("deadline_cap_ms", vec![json!(0), json!(50001)]),
        ("ttft_budget_s", vec![json!(0.0), json!(-1.0)]),
        ("t_fixed_s", vec![json!(-0.1)]),
        ("h2d_bytes_per_s_per_gpu", vec![json!(0)]),
        ("prefetch_window", vec![json!(1), json!(5)]),
    ] {
        for val in vals {
            let mut v = good.clone();
            v["read_policy"][k] = val.clone();
            cases.push((format!("bad read_policy.{k}={val}"), v));
        }
    }
    for k in ["a_s_per_tok", "b_s_per_tok2"] {
        let mut v = good.clone();
        v["read_policy"]["prefill_cost"][k] = json!(-1.0);
        cases.push((format!("bad prefill {k}"), v));
        let mut v2 = good.clone();
        v2["read_policy"]["prefill_cost"]
            .as_object_mut()
            .unwrap()
            .remove(k);
        cases.push((format!("missing prefill {k}"), v2));
    }
    {
        let mut v = good.clone();
        v["read_policy"]
            .as_object_mut()
            .unwrap()
            .remove("prefill_cost");
        cases.push(("missing prefill_cost".into(), v));
    }
    // write_policy validation.
    for (k, vals) in [
        ("admission", vec![json!("bogus")]),
        ("claim_mode", vec![json!("bogus"), json!("SYNC")]),
        ("durability", vec![json!("bogus"), json!("DURABLE")]),
        ("static_rate_bytes_s", vec![json!(0)]),
        (
            "durability_by_class",
            vec![json!({"auto":"bogus"}), json!({"bad":"temp"}), json!([])],
        ),
    ] {
        for val in vals {
            let mut v = good.clone();
            v["write_policy"][k] = val.clone();
            cases.push((format!("bad write_policy.{k}={val}"), v));
        }
    }
    // rdma validation.
    for (k, vals) in [
        ("mode", vec![json!("bogus"), json!(5)]),
        ("transfer_timeout_ms", vec![json!(0)]),
        (
            "agent_name",
            vec![json!(""), json!("中"), json!("x".repeat(129))],
        ),
    ] {
        for val in vals {
            let mut v = good.clone();
            v["rdma"][k] = val.clone();
            cases.push((format!("bad rdma.{k}={val}"), v));
        }
    }
    // features type/enum/interlock validation (Python-implemented checks).
    for (k, val) in [
        ("read_exec", json!(5)),
        ("read_stop", json!(1)),
        ("get_retries", json!("2")),
        ("catalog_urls", json!("x")),
        ("fp_verify", json!("bogus")),
    ] {
        let mut v = good.clone();
        v["features"] = json!({k: val});
        cases.push((format!("bad features.{k}"), v));
    }
    {
        let mut v = good.clone();
        v["namespace"]["weights_epoch"] = json!("fenced");
        v["features"] = json!({"fp_verify":"off"});
        cases.push(("fenced fp_verify off".into(), v));
    }
    {
        let mut v = good.clone();
        v["features"] = json!({"catalog_urls": ["http://a:1", "http://a:1"]});
        cases.push(("dup catalog_urls".into(), v));
    }
    {
        let mut v = good.clone();
        v["features"] = json!({"catalog_urls": ["http://a"]});
        v["catalog_url"] = json!("http://b:2");
        cases.push(("catalog_urls invalid entry".into(), v));
    }
    for (label, val) in [
        ("io threads 0", json!({"io":{"threads":0}})),
        (
            "prefetch_window 5",
            json!({"read_policy":{"prefetch_window":5,"prefill_cost":{"a_s_per_tok":0.0,"b_s_per_tok2":0.0}}}),
        ),
        ("empty endpoints", json!({"endpoints":[]})),
        ("p99_s 0", json!({"breaker":{"p99_s":0.0}})),
        (
            "ttft_budget_s 0",
            json!({"read_policy":{"ttft_budget_s":0.0,"prefill_cost":{"a_s_per_tok":0.0,"b_s_per_tok2":0.0}}}),
        ),
    ] {
        let mut v = good.clone();
        for (k, val) in val.as_object().unwrap() {
            v[k] = val.clone();
        }
        cases.push((label.into(), v));
    }

    // Valid cases that must continue to parse.
    for v in [
        good.clone(),
        {
            let mut x = good.clone();
            x["io"]["segment_max_bytes"] = json!(0);
            x
        },
        {
            let mut x = good.clone();
            x["type"] = json!("RustFSKVTier");
            x["module_path"] = json!("kvs3.vllm_tier");
            x["locality"] = json!("REMOTE");
            x["access_mode"] = json!("readwrite");
            x["enable_kv_events"] = json!(false);
            x["backpressure"] = json!({
                "backpressure_cls":"EMABackpressureDetector",
                "policy_cls":"ThrottledDropPolicy",
                "high_water_s":0.05,
                "low_water_s":0.025
            });
            x
        },
    ] {
        assert!(
            EngineConfig::parse(&v.to_string(), 4096).is_ok(),
            "valid config rejected: {v}"
        );
    }
    // Type mismatches across every nested section bring the differential
    // corpus well past 200 cases (generated from the schema field lists).
    for (section, keys) in [
        (
            "io",
            vec![
                "threads",
                "cpu_list",
                "connections",
                "max_inflight_reads",
                "max_inflight_puts",
                "get_timeout_ms",
                "put_timeout_ms",
                "link_bytes_per_s",
                "fleet_size",
                "segment_max_chunks",
                "segment_max_bytes",
                "segment_gap_max_rows",
            ],
        ),
        ("breaker", vec!["error_rate", "p99_s", "open_s"]),
        (
            "read_policy",
            vec![
                "mode",
                "gamma",
                "min_load_tokens",
                "deadline_beta",
                "deadline_floor_ms",
                "deadline_cap_ms",
                "ttft_budget_s",
                "t_fixed_s",
                "h2d_bytes_per_s_per_gpu",
                "prefetch_window",
            ],
        ),
        (
            "write_policy",
            vec![
                "admission",
                "min_store_prompt_tokens",
                "frontier_window_tokens",
                "session_decode_blocks",
                "prefix_closed",
                "static_rate_bytes_s",
                "max_pending_bytes",
                "allow_unclaimed_writes",
                "write_burst_bytes",
                "enforce_write_budget",
                "claim_mode",
                "durability",
                "temp_bucket",
            ],
        ),
        (
            "rdma",
            vec![
                "enabled",
                "put_enabled",
                "mode",
                "agent_name",
                "transfer_timeout_ms",
                "release_margin_ms",
                "require",
                "adaptive_fallback",
                "decline_threshold",
                "fallback_cooldown_ms",
            ],
        ),
        (
            "namespace",
            vec![
                "model_fp",
                "hash_algo",
                "weights_epoch",
                "tenant_partition",
                "weights_version_file",
            ],
        ),
    ] {
        for k in keys {
            let mut v = good.clone();
            v[section][k] = json!([]);
            cases.push((format!("type {section}.{k}"), v));
        }
    }
    for k in [
        "type",
        "module_path",
        "locality",
        "access_mode",
        "enable_kv_events",
        "endpoints",
        "bucket",
        "region",
        "credentials_file",
        "mac_key_file",
        "catalog_token_file",
        "catalog_meta_bucket",
        "catalog_url",
        "startup_probe",
        "trust_client_hints",
        "gateway_hmac_key_file",
        "allow_hybrid",
    ] {
        let mut v = good.clone();
        v[k] = json!([]);
        cases.push((format!("type top {k}"), v));
    }
    assert!(cases.len() >= 200, "differential cases {}", cases.len());
    for (label, v) in cases {
        let err = EngineConfig::parse(&v.to_string(), 4096);
        assert!(err.is_err(), "case {label} should be rejected: {v}");
    }
    // segment_max_bytes=0 normalizes to the Python default.
    {
        let mut v = good.clone();
        v["io"]["segment_max_bytes"] = json!(0);
        let cfg = EngineConfig::parse(&v.to_string(), 4096).unwrap();
        assert_eq!(cfg.io.segment_max_bytes, SEGMENT_MAX_BYTES_DEFAULT);
    }
}

#[test]
fn c165_shipped_vllm_templates_parse_validly() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/vllm");
    let mut count = 0usize;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let Some(tier) = v
            .get("kv_connector_extra_config")
            .and_then(|e| e.get("secondary_tiers"))
            .and_then(|t| t.get(0))
        else {
            continue;
        };
        if tier.get("type").and_then(|t| t.as_str()) != Some("RustFSKVTier") {
            continue;
        }
        let cfg = EngineConfig::parse(&tier.to_string(), 4096)
            .unwrap_or_else(|e| panic!("template {} failed: {e}", path.display()));
        // CS-04 all-durable map is present in shipped templates.
        assert_eq!(
            cfg.write_policy.durability_for_class("auto"),
            "durable",
            "{}",
            path.display()
        );
        count += 1;
    }
    assert!(count >= 4, "parsed {count} templates");
}

#[test]
fn c163_default_durability_by_class_is_all_durable() {
    let m = default_durability_by_class();
    assert_eq!(m.get("auto").map(String::as_str), Some("durable"));
    assert_eq!(m.get("session").map(String::as_str), Some("durable"));
    assert_eq!(m.get("shared").map(String::as_str), Some("durable"));
    let cfg = EngineConfig::parse(&valid_c165_value().to_string(), 4096).unwrap();
    assert_eq!(cfg.write_policy.durability_for_class("auto"), "durable");
    assert_eq!(cfg.write_policy.durability_for_class("session"), "durable");
    assert_eq!(cfg.write_policy.durability_for_class("shared"), "durable");
    assert_eq!(cfg.write_policy.durability, "durable");
}

#[test]
fn c263_default_feature_flags_match_section_3_6_introduced_defaults() {
    use crate::config::Feat;
    let cfg = EngineConfig::parse(&valid_c165_value().to_string(), 4096).unwrap();
    let f = Feat::resolve(&cfg.features, &cfg);
    // §3.6 introduced defaults (R5.0, flips are KPI-gated and not active).
    assert!(!f.read_v2);
    assert!(!f.read_stop);
    assert!(!f.admission_v2);
    assert!(!f.endpoint_on);
    assert!(f.endpoint_observe);
    assert_eq!(f.get_retries, 0);
    assert_eq!(f.tentative_wait_ms, 300);
    assert!(!f.rcv_lowat);
    assert!(!f.prefault);
    assert!(!f.cpu_auto_numa);
    assert!(!f.write_partial_grant);
    assert!(!f.hot_ready);
    assert!(!f.seg2_read);
    assert!(!f.seg2_write);
    // Safety feature defaults are false / fp_verify=on.
    let defaults = crate::config::FeaturesCfg::default();
    assert!(!defaults.segment_v1_unsafe());
    assert!(!defaults.rdma_unsafe());
    assert!(!defaults.fenced_unversioned_unsafe());
    assert_eq!(defaults.fp_verify(), "on");
    assert_eq!(defaults.rdma_capi_path(), "");
    assert_eq!(defaults.rdma_server_timeout_s(), 10);
    assert_eq!(defaults.mac_key_prev_file(), "");
    // Explicit flip container values resolve as expected.
    let mut cfg2 = cfg.clone();
    cfg2.features.read_exec = Some("v2".into());
    cfg2.features.read_stop = Some(true);
    cfg2.features.admission_bw = Some("v2".into());
    cfg2.features.endpoint_health = Some("on".into());
    cfg2.features.get_retries = Some(2);
    let f2 = Feat::resolve(&cfg2.features, &cfg2);
    assert!(f2.read_v2 && f2.read_stop && f2.admission_v2);
    assert!(f2.endpoint_on && !f2.endpoint_observe);
    assert_eq!(f2.get_retries, 2);
    // seg2_read/seg2_write dependency clamps like Python evaluate_dependencies.
    let mut cfg3 = cfg.clone();
    cfg3.features.seg2_read = Some(true);
    cfg3.features.seg2_write = Some(true);
    let f3 = Feat::resolve(&cfg3.features, &cfg3);
    assert!(!f3.seg2_read && !f3.seg2_write);
    // tentative_wait_ms clamps to [0, 2000].
    cfg3.features.tentative_wait_ms = Some(5000);
    assert_eq!(Feat::resolve(&cfg3.features, &cfg3).tentative_wait_ms, 2000);
}

#[test]
fn c165_validate_config_delegates_strict_parse() {
    use pyo3::Python;
    crate::tests::ensure_python();
    let good = valid_c165_value();
    Python::with_gil(|_py| {
        assert!(crate::validate_config(&good.to_string()).is_ok());
    });
    let mut bad = good.clone();
    bad["bogus"] = json!(1);
    Python::with_gil(|_py| {
        assert!(crate::validate_config(&bad.to_string()).is_err());
    });
    let mut bad2 = good.clone();
    bad2["endpoints"] = json!([]);
    assert!(crate::validate_config(&bad2.to_string()).is_err());
}

#[test]
fn c159_prefetch_unsafe_legacy_field_ignored_and_prefetch_window_must_be_zero() {
    let mut v = valid_c165_value();
    v["features"] = json!({"prefetch_unsafe": true});
    assert!(EngineConfig::parse(&v.to_string(), 4096).is_ok());
    let mut z = valid_c165_value();
    z["read_policy"]["prefetch_window"] = json!(0);
    assert!(EngineConfig::parse(&z.to_string(), 4096).is_ok());
    let mut nz = valid_c165_value();
    nz["read_policy"]["prefetch_window"] = json!(1);
    assert!(EngineConfig::parse(&nz.to_string(), 4096).is_err());
}
