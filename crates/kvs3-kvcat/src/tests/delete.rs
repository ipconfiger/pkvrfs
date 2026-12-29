use super::*;

#[test]
fn delete_state_machine_gen_and_backoff() {
    assert_eq!(denied_backoff_ms(1), 5_000);
    assert_eq!(denied_backoff_ms(2), 10_000);
    assert_eq!(denied_backoff_ms(99), 300_000);
    assert_eq!(unknown_backoff_ms(1), 1_000);
    assert_eq!(unknown_backoff_ms(99), 30_000);
    let mut e = DeleteEntry::tomb(5);
    assert!(!e.begin_delete(4, 100));
    assert!(e.begin_delete(5, 100));
    assert_eq!(e.state, DeleteState::Deleting);
    // Generation recheck rejects stale outcome.
    assert!(!e.on_result(4, DeleteOutcome::Deleted, 200));
    assert!(!e.on_result(5, DeleteOutcome::Denied, 200));
    assert_eq!(e.state, DeleteState::Tomb);
    assert_eq!(e.next_ms, 200 + 5_000);
    // Re-begin after backoff.
    let start = e.next_ms;
    assert!(e.begin_delete(5, start));
    assert!(!e.on_result(5, DeleteOutcome::Unknown, start));
    assert_eq!(e.state, DeleteState::Deleting);
    assert_eq!(e.next_ms, start + 1_000);
    let mut p = DeleteEntry::tomb(1);
    p.begin_delete(1, 0);
    assert!(!p.on_result(1, DeleteOutcome::Denied, 1000));
    assert!(p.begin_delete(1, p.next_ms));
    assert!(p.on_result(1, DeleteOutcome::Denied, 1000 + PARK_AFTER_MS));
    assert!(p.parked(1000 + PARK_AFTER_MS));
}
