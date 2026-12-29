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
    assert!(log_dropped_total() > before);
}
