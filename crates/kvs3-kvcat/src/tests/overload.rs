use super::*;

#[tokio::test]
async fn lane_admission_and_queue_limit() {
    let lane = Lane::new(1, 1, 20);
    let p1 = lane.enter().await;
    assert!(p1.is_some());
    // Queue is full with max_waiting=1 and no permit: second caller rejected.
    let lane_small = Lane::new(1, 0, 5);
    let held = lane_small.enter().await;
    assert!(held.is_some());
    assert!(lane_small.enter().await.is_none());
    drop(held);
    assert!(lane_small.enter().await.is_some());
    let lane2 = Lane::new(2, 4, 50);
    let a = lane2.enter().await;
    let b = lane2.enter().await;
    assert!(a.is_some() && b.is_some());
    drop(p1);
}
