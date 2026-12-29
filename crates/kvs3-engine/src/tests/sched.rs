use super::*;

#[test]
fn priority_and_aging() {
    // Shorter remaining bytes first at same wait.
    assert!(priority(100.0, 0.0) < priority(200.0, 0.0));
    // Longer wait reduces priority value (aging).
    assert!(priority(200.0, 5.0) < priority(200.0, 0.0));
    assert_eq!(priority(100.0, -1.0), 100.0);
    assert_eq!(priority(0.0, 100.0), 0.0);
}

#[test]
fn pick_next_and_read_priority() {
    let c = [(300.0, 0.0), (100.0, 0.0), (200.0, 0.0)];
    assert_eq!(pick_next_read(&c), Some(1));
    // Old job overtakes a slightly shorter fresh job after aging.
    let c = [(100.0, 0.0), (110.0, 30.0)];
    assert_eq!(pick_next_read(&c), Some(1));
    assert_eq!(pick_next_read(&[]), None);
    assert_eq!(pick_next_read(&[(5.0, 1.0)]), Some(0));
    assert!(should_start_write(0, 1, 0.0));
    assert!(!should_start_write(1, 1, 0.0));
    // Aging lets an old PUT start under continuous reads.
    assert!(should_start_write(1, 1, WRITE_AGING_S));
    assert!(should_start_write(5, 1, WRITE_AGING_S + 0.5));
    assert!(!should_start_write(0, 0, 100.0));
    // Reads still get picked first while the write is fresh.
    assert!(!should_start_write(2, 3, WRITE_AGING_S - 0.1));
}
