use super::*;
use crate::shim::Arc;

#[cfg(not(loom))]
#[test]
fn finish_hands_off_once() {
    let lease = SlotLease::new(vec![0u32, 0u32]);
    assert_eq!(lease.len(), 2);
    assert!(!lease.is_empty());
    assert_eq!(lease.writers(), 2);
    lease.write_row(0, 10);
    lease.write_row(1, 20);
    assert!(!lease.finish());
    assert_eq!(lease.writers(), 1);
    assert!(lease.finish());
    assert_eq!(lease.writers(), 0);
    // The consumer owns every row after the last finish().
    assert_eq!(lease.with_row(0, |v| *v), 10);
    assert_eq!(lease.with_row(1, |v| *v), 20);
    lease.with_row_mut(0, |v| *v += 1);
    lease.with_row_mut(1, |v| *v += 1);
    assert_eq!(lease.with_row(0, |v| *v), 11);
    assert_eq!(lease.with_row(1, |v| *v), 21);
}

#[cfg(not(loom))]
#[test]
fn two_writers_publish_one_winner() {
    let lease = Arc::new(SlotLease::new(vec![0u32, 0u32]));
    let a = lease.clone();
    let t1 = std::thread::spawn(move || {
        a.write_row(0, 11);
        if a.finish() {
            assert_eq!(a.with_row(0, |v| *v), 11);
            assert_eq!(a.with_row(1, |v| *v), 22);
            a.with_row_mut(0, |v| *v += 1);
            a.with_row_mut(1, |v| *v += 1);
        }
    });
    let b = lease.clone();
    let t2 = std::thread::spawn(move || {
        b.write_row(1, 22);
        if b.finish() {
            assert_eq!(b.with_row(0, |v| *v), 11);
            assert_eq!(b.with_row(1, |v| *v), 22);
            b.with_row_mut(0, |v| *v += 1);
            b.with_row_mut(1, |v| *v += 1);
        }
    });
    t1.join().unwrap();
    t2.join().unwrap();
    assert_eq!(lease.writers(), 0);
    let sum = lease.with_row(0, |v| *v) + lease.with_row(1, |v| *v);
    assert_eq!(sum, 33 + 2);
}

#[cfg(loom)]
fn run_model() {
    use crate::shim::thread;
    loom::model(|| {
        let lease = Arc::new(SlotLease::new(vec![0u32, 0u32]));
        let l1 = lease.clone();
        let t1 = thread::spawn(move || {
            l1.write_row(0, 11);
            if l1.finish() {
                // The winner immediately reads and writes both rows.
                l1.with_row(0, |v| assert_eq!(*v, 11));
                l1.with_row(1, |v| assert_eq!(*v, 22));
                l1.with_row_mut(0, |v| *v += 1);
                l1.with_row_mut(1, |v| *v += 1);
            }
        });
        let l2 = lease.clone();
        let t2 = thread::spawn(move || {
            l2.write_row(1, 22);
            if l2.finish() {
                l2.with_row(0, |v| assert_eq!(*v, 11));
                l2.with_row(1, |v| assert_eq!(*v, 22));
                l2.with_row_mut(0, |v| *v += 1);
                l2.with_row_mut(1, |v| *v += 1);
            }
        });
        t1.join().unwrap();
        t2.join().unwrap();
    });
}

// Normal configuration passes. With --cfg planted_early_release the finish()
// decrement is Relaxed, so the winner's accesses to the two rows are not
// ordered after the other writer's write; loom reports the concurrent access
// and this test fails, proving the model still catches the defect.
#[cfg(loom)]
#[test]
fn slot_lease_model() {
    run_model();
}
