use super::*;

#[cfg(not(loom))]
#[test]
fn dp15_u2_publish_queue_matches_model() {
    let mut q: PublishQueue<u32, u32, std::collections::hash_map::RandomState> =
        PublishQueue::new(4, "ns");
    assert!(q.push(1, 10));
    assert!(q.push(2, 20));
    assert!(q.push(1, 11)); // same key replaces in place
    assert_eq!(q.len(), 2);
    assert_eq!(q.pop_batch(8, |_| 1, 100), vec![(1, 11), (2, 20)]);
    assert!(q.is_empty());

    // Capacity: 4 distinct keys max.
    for k in 0..4 {
        assert!(q.push(k, k));
    }
    assert!(!q.push(9, 9));
    assert!(q.push(0, 100)); // existing key still replaces
    let batch = q.pop_batch(2, |_| 1, 100);
    assert_eq!(batch, vec![(0, 100), (1, 1)]);

    // Failed batch requeue: newer queued value wins, older batch value dropped.
    let mut q2: PublishQueue<u32, u32, std::collections::hash_map::RandomState> =
        PublishQueue::new(8, "ns");
    assert!(q2.push(5, 50));
    q2.requeue(vec![(1, 10), (2, 20), (5, 49)]);
    let got = q2.pop_batch(8, |_| 1, 100);
    // Order: requeued batch in original order, then existing key 5.
    assert_eq!(got, vec![(1, 10), (2, 20), (5, 50)]);
}

#[cfg(not(loom))]
#[test]
fn dp15_u2_4096_push_pop_fast() {
    let mut q: PublishQueue<u32, u32, std::collections::hash_map::RandomState> =
        PublishQueue::new(4096, "ns");
    let t = std::time::Instant::now();
    for k in 0..4096 {
        assert!(q.push(k, k));
    }
    let batch = q.pop_batch(4096, |_| 8, usize::MAX);
    assert_eq!(batch.len(), 4096);
    drop(batch);
    assert!(t.elapsed() < std::time::Duration::from_millis(200));
    assert!(q.is_empty());
}

#[cfg(loom)]
#[test]
fn dp15_l1_publish_queue_push_pop_requeue_model() {
    use crate::lock::Lock;
    loom::model(|| {
        let q: Lock<PublishQueue<u32, u32, std::collections::hash_map::RandomState>> =
            Lock::new(PublishQueue::new(4, "ns"));
        assert!(q.lock().push(1, 10));
        assert!(q.lock().push(2, 20));
        let batch = q.lock().pop_batch(2, |_| 1, 100);
        assert_eq!(batch.len(), 2);
        // Requeue an older batch while a newer value for key 2 is queued.
        assert!(q.lock().push(2, 22));
        let dropped = q.lock().requeue(vec![(1, 9), (2, 19)]);
        assert!(dropped.is_empty());
        let got = q.lock().pop_batch(8, |_| 1, 100);
        assert_eq!(got, vec![(1, 9), (2, 22)]);
        assert!(q.lock().is_empty());
    });
}
