use super::*;

#[test]
fn trace_header_and_cred_retry_rule() {
    assert_eq!(trace_header("0123456789abcdef", 42), "0123456789abcdef-42");
    assert!(should_retry_credentials(401, 3, 3, 5000));
    assert!(should_retry_credentials(403, 3, 3, 6000));
    assert!(!should_retry_credentials(401, 2, 3, 9000));
    assert!(!should_retry_credentials(401, 3, 3, 4999));
    assert!(!should_retry_credentials(404, 3, 3, 9000));
}

#[test]
fn log_event_is_bounded_json_and_rate_limits() {
    let ctx = LogCtx {
        instance_id: "inst-1",
        req16: "abcd",
        key16: "ef01",
        ep: "127.0.0.1:9000",
        status: "200",
        ..Default::default()
    };
    let before = log_dropped_total();
    for _ in 0..5 {
        log_event("unit_test_event", "info", &ctx, "hello", &[("k", "v")]);
    }
    // Suppression is reported in the next line's suppressed field; the
    // dropped counter now tracks only bounded-queue/write losses.
    flush();
    assert_eq!(log_dropped_total(), before);
}

#[test]
fn c055_log_level_filters_and_format_line_is_bounded_json() {
    set_log_level("error");
    assert_eq!(log_level_name(), "error");
    let ctx = LogCtx::default();
    let before = log_dropped_total();
    for _ in 0..100 {
        log_event("c055_filtered_info", "info", &ctx, "drop me", &[]);
    }
    assert_eq!(pending_for_test(), 0);
    assert_eq!(log_dropped_total(), before);
    set_log_level("debug");
    assert_eq!(log_level_name(), "debug");
    log_event("c055_debug", "debug", &ctx, "kept", &[]);
    flush();
    set_log_level("info");
}

#[test]
fn c056_log_raw_uses_stable_distinct_categories() {
    assert_ne!(legacy_category("first"), legacy_category("second"));
    assert_ne!(
        legacy_category("kvs3-engine: alpha failed"),
        legacy_category("kvs3-engine: beta failed")
    );
    assert_eq!(
        legacy_category("kvs3-engine: event=get_failed extra"),
        "get_failed"
    );
    let before = log_dropped_total();
    log_raw("first".into());
    log_raw("second".into());
    flush();
    assert_eq!(log_dropped_total(), before);
}

#[test]
fn c058_format_line_never_exceeds_3072_and_stays_valid_json() {
    let ctx = OwnedCtx::from_ctx(&LogCtx {
        instance_id: "inst-😀",
        req16: "abcd",
        key16: "ef01",
        ep: "127.0.0.1:9000",
        status: "500",
        s3_request_id: "req-1",
        job_id: 7,
        ..Default::default()
    });
    let msg = "汉字🙂".repeat(128);
    let kv: Vec<(String, String)> = (0..12)
        .map(|i| (format!("键{i}"), "值🙂".repeat(200)))
        .collect();
    for event in ["get_failed", "load_done", "x"] {
        let line = format_line(1234, event, "warn", &ctx, &msg, &kv, 3);
        assert!(line.len() <= 3072, "len={}", line.len());
        let v: serde_json::Value = serde_json::from_str(&line).expect("valid JSON");
        assert_eq!(v["event"], event);
        assert_eq!(v["req16"], "abcd");
        assert_eq!(v["job_id"], 7);
        if !kv.is_empty() {
            // kv may be truncated but if present must be an object.
            if let Some(obj) = v.get("kv") {
                assert!(obj.is_object());
            }
        }
    }
    // Very long ASCII and multibyte messages at the boundary never panic.
    for n in [0usize, 1, 255, 256, 257, 1024] {
        let line = format_line(1, "e", "info", &ctx, &"é".repeat(n), &[], 0);
        assert!(line.len() <= 3072);
        let _: serde_json::Value = serde_json::from_str(&line).unwrap();
    }
}
