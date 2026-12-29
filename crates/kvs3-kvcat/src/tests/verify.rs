use super::*;

#[test]
fn reporter_isolates_after_bad_majority() {
    let mut r = Reporter::default();
    // 19 rejections: not isolated yet.
    for i in 0..19u64 {
        assert!(!r.on_verdict(true, 1000 + i));
    }
    assert!(!r.isolated(2000));
    // 20th triggers (>50%).
    assert!(r.on_verdict(true, 1100));
    assert!(r.isolated(1100));
    assert!(!r.isolated(1100 + REPORTER_ISOLATE_MS));
    // Mostly good verdicts do not isolate.
    let mut g = Reporter::default();
    for i in 0..30u64 {
        assert!(!g.on_verdict(i % 5 == 0, 1000 + i));
    }
    assert!(!g.isolated(1100));
}

#[test]
fn reason_classification() {
    assert_eq!(verify_kind("404"), VerifyKind::Head);
    assert_eq!(verify_kind("xxh3"), VerifyKind::Body);
    assert_eq!(verify_kind("mac"), VerifyKind::Never);
    assert_eq!(verify_kind("other"), VerifyKind::Never);
}
