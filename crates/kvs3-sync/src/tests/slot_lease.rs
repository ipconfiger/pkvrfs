use super::*;
use crate::shim::Arc;

#[cfg(not(loom))]
#[test]
fn finish_hands_off_once() {
    let lease = SlotLease::new(vec![0u32, 0u32]);
    assert_eq!(lease.len(), 2);
    assert!(!lease.is_empty());
    assert_eq!(lease.writers(), 2);
    let mut s0 = lease.claim(0).unwrap();
    let mut s1 = lease.claim(1).unwrap();
    // A second claim of the same row is refused in safe code.
    assert!(lease.claim(0).is_none());
    s0.write(10);
    s1.write(20);
    assert!(s0.finish().is_none());
    assert_eq!(lease.writers(), 1);
    // After finish the row cannot be re-claimed.
    assert!(lease.claim(0).is_none());
    let mut done = s1.finish().expect("last writer owns rows");
    assert_eq!(lease.writers(), 0);
    assert_eq!(done.with_row(0, |v| *v), 10);
    assert_eq!(done.with_row(1, |v| *v), 20);
    done.with_row_mut(0, |v| *v += 1);
    done.with_row_mut(1, |v| *v += 1);
    assert_eq!(done.with_row(0, |v| *v), 11);
    assert_eq!(done.with_row(1, |v| *v), 21);
}

#[cfg(not(loom))]
#[test]
fn two_writers_publish_one_winner() {
    let lease = Arc::new(SlotLease::new(vec![0u32, 0u32]));
    let a = lease.clone();
    let t1 = std::thread::spawn(move || {
        let mut slot = a.claim(0).unwrap();
        slot.write(11);
        let mut done = slot.finish()?;
        assert_eq!(done.with_row(0, |v| *v), 11);
        assert_eq!(done.with_row(1, |v| *v), 22);
        done.with_row_mut(0, |v| *v += 1);
        done.with_row_mut(1, |v| *v += 1);
        Some(done.with_row(0, |v| *v) + done.with_row(1, |v| *v))
    });
    let b = lease.clone();
    let t2 = std::thread::spawn(move || {
        let mut slot = b.claim(1).unwrap();
        slot.write(22);
        let mut done = slot.finish()?;
        assert_eq!(done.with_row(0, |v| *v), 11);
        assert_eq!(done.with_row(1, |v| *v), 22);
        done.with_row_mut(0, |v| *v += 1);
        done.with_row_mut(1, |v| *v += 1);
        Some(done.with_row(0, |v| *v) + done.with_row(1, |v| *v))
    });
    let r1 = t1.join().unwrap();
    let r2 = t2.join().unwrap();
    assert_eq!(lease.writers(), 0);
    assert_eq!(r1.into_iter().chain(r2).collect::<Vec<_>>(), vec![33 + 2]);
}

#[cfg(not(loom))]
#[test]
fn c078_same_row_claim_is_unique_and_finished_lease_is_exclusive() {
    use std::sync::Barrier;
    let lease = Arc::new(SlotLease::new(vec![0u32]));
    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for v in [7u32, 9u32] {
        let l = lease.clone();
        let b = barrier.clone();
        handles.push(std::thread::spawn(move || {
            b.wait();
            let mut slot = l.claim(0)?;
            slot.write(v);
            let done = slot.finish()?;
            Some(done.with_row(0, |x| *x))
        }));
    }
    let results: Vec<Option<u32>> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    // Exactly one thread claimed row 0 and became the last (only) writer.
    let winners: Vec<u32> = results.into_iter().flatten().collect();
    assert_eq!(winners.len(), 1);
    assert!(winners[0] == 7 || winners[0] == 9);
    // No safe path re-claims or aliases the finished row.
    assert!(lease.claim(0).is_none());
    // Dropping an unfinished claim never yields a FinishedLease.
    let lease2 = SlotLease::new(vec![0u32]);
    {
        let mut slot = lease2.claim(0).unwrap();
        slot.write(3);
        // slot dropped without finish
    }
    assert_eq!(lease2.writers(), 1);
    assert!(lease2.claim(0).is_none());
}

#[cfg(loom)]
fn run_model() {
    use crate::shim::thread;
    loom::model(|| {
        let lease = Arc::new(SlotLease::new(vec![0u32, 0u32]));
        let l1 = lease.clone();
        let t1 = thread::spawn(move || {
            let mut slot = l1.claim(0).unwrap();
            slot.write(11);
            let mut done = slot.finish()?;
            // The winner immediately reads and writes both rows.
            done.with_row(0, |v| assert_eq!(*v, 11));
            done.with_row(1, |v| assert_eq!(*v, 22));
            done.with_row_mut(0, |v| *v += 1);
            done.with_row_mut(1, |v| *v += 1);
            Some(done.len())
        });
        let l2 = lease.clone();
        let t2 = thread::spawn(move || {
            let mut slot = l2.claim(1).unwrap();
            slot.write(22);
            let mut done = slot.finish()?;
            done.with_row(0, |v| assert_eq!(*v, 11));
            done.with_row(1, |v| assert_eq!(*v, 22));
            done.with_row_mut(0, |v| *v += 1);
            done.with_row_mut(1, |v| *v += 1);
            Some(done.len())
        });
        let a = t1.join().unwrap();
        let b = t2.join().unwrap();
        assert_eq!(a.into_iter().chain(b).collect::<Vec<_>>(), vec![2]);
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
