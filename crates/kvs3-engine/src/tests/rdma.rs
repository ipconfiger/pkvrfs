use super::*;

#[test]
fn base64_encoding_matches_standard_padding() {
    assert_eq!(base64_encode(b"sim-md"), "c2ltLW1k");
    assert_eq!(base64_encode(b"a"), "YQ==");
    assert_eq!(base64_encode(b"ab"), "YWI=");
    assert_eq!(base64_encode(b"abc"), "YWJj");
    assert_eq!(base64_encode(b""), "");
}

#[test]
fn simulated_transport_formats_headers_and_can_fail() {
    let t = SimulatedRdmaTransport::new();
    assert_eq!(t.agent, "sim");
    assert_eq!(t.metadata, "c2ltLW1k");
    let h = t.request_headers(0x1234, 64).unwrap();
    assert_eq!(h.agent, "sim");
    assert_eq!(h.metadata, "c2ltLW1k");
    assert_eq!(h.buffer, "dram:0:0x1234:64");
    let mut custom = SimulatedRdmaTransport::new();
    custom.buffer_override = Some("dram:1:0x0:0".into());
    assert_eq!(custom.request_headers(1, 2).unwrap().buffer, "dram:1:0x0:0");
    let failing = SimulatedRdmaTransport::failing();
    assert!(failing.request_headers(1, 2).is_err());
}

#[test]
fn default_agent_name_is_sanitized_and_truncated() {
    assert_eq!(default_agent_name("abc"), "kvs3-abc");
    let long = "x".repeat(200);
    let n = default_agent_name(&long);
    assert_eq!(n.len(), 128);
    assert!(n.starts_with("kvs3-"));
    let weird = default_agent_name("a\u{4e2d}b\nc");
    assert!(weird.bytes().all(|b| (0x20..=0x7e).contains(&b)));
    assert!(agent_name_valid(&weird));
    assert!(!agent_name_valid(""));
    assert!(!agent_name_valid(&"x".repeat(129)));
    assert!(!agent_name_valid("bad\nname"));
    assert!(!agent_name_valid("\u{4e2d}"));
}

#[test]
fn create_transport_disabled_and_missing_library_fail_open() {
    let mut cfg = crate::config::EngineConfig::parse(
        r#"{"endpoints":["http://127.0.0.1:1"],"bucket":"kv-tier1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"},"instance_id":"inst-x"}"#,
        64,
    )
    .unwrap();
    assert!(create_transport(&cfg, 0x1000, 64).is_none());
    // mode=http never initializes NIXL even if legacy enabled=true.
    let http_cfg = crate::config::EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:1"],"bucket":"kv-tier1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"},"instance_id":"inst-x","rdma":{"mode":"http","enabled":true,"require":true}}"#,
            64,
        )
        .unwrap();
    assert_eq!(
        http_cfg.rdma.resolved_mode,
        crate::config::TransportMode::Http
    );
    assert!(create_transport(&http_cfg, 0x1000, 64).is_none());
    cfg = crate::config::EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:1"],"bucket":"kv-tier1","catalog_url":"http://127.0.0.1:7070","namespace":{"model_fp":"aaaaaaaaaaaaaaaa","hash_algo":"sha256_cbor","weights_epoch":"static"},"instance_id":"inst-x","rdma":{"enabled":true}}"#,
            64,
        )
        .unwrap();
    assert_eq!(cfg.rdma.resolved_mode, crate::config::TransportMode::Rdma);
    // On hosts without libnixl_capi.so initialization fails and falls back
    // to HTTP; when the library is present we only verify no panic/abort.
    if NixlRdmaTransport::new("kvs3-test", 0x1000, 64).is_err() {
        assert!(create_transport(&cfg, 0x1000, 64).is_none());
    }
    // Invalid name / empty region are rejected before dlopen.
    assert!(NixlRdmaTransport::new("", 0x1000, 64).is_err());
    assert!(NixlRdmaTransport::new("ok", 0x1000, 0).is_err());
}
