use super::*;
use kvs3_common::proto::Delta;

fn d(seq: u64, adds: usize) -> Delta {
    Delta {
        seq,
        adds: Vec::new(),
        removes: (0..adds).map(|i| format!("k{seq}-{i}")).collect(),
        tentative: Vec::new(),
        timeline: 0,
    }
}

#[test]
fn change_log_coverage_and_limits() {
    let mut log = ChangeLog::new(4);
    log.push(1, d(1, 2));
    log.push(2, d(2, 2));
    assert!(log.covers(0));
    assert_eq!(log.slice(0, 0).len(), 2);
    log.push(3, d(3, 2));
    assert!(log.len() < 3, "oldest entry evicted past change cap");
    assert!(log.floor >= 1);
    let old = log.reset(10);
    assert!(!old.is_empty());
    assert_eq!(log.floor, 10);
    assert!(!log.covers(9));
    assert!(log.covers(10));
    assert!(log.is_empty());
}
