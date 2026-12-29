use super::*;

#[test]
fn safe_seq_cases() {
    let h = [(1u64, 10u64), (2, 20), (5, 30)];
    assert_eq!(safe_seq(&h, 1), 20);
    assert_eq!(safe_seq(&h, 2), 30);
    assert_eq!(safe_seq(&h, 5), u64::MAX);
    assert_eq!(safe_seq(&h, 0), 0);
    assert_eq!(safe_seq(&[], 1), 0);
    // Skipping several generations picks the minimum fork_seq.
    let h2 = [(1, 10), (2, 50), (3, 40), (4, 60)];
    assert_eq!(safe_seq(&h2, 1), 40);
}
