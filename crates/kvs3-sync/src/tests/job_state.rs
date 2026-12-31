use super::*;

#[cfg(not(loom))]
#[test]
fn dp03_u1_random_ops_match_naive_model() {
    // Deterministic LCG; no extra dev-dependency needed.
    let mut s = 0x94d0_49bb_1331_11ebu64;
    let mut next_rand = || {
        s = s.wrapping_mul(6364136223846793005).wrapping_add(1);
        (s >> 33) as u32
    };
    for rows in [0usize, 1, 3, 17, 255] {
        let j = JobState::new(rows);
        let (mut model_next, mut model_inflight, mut model_done, mut model_stop) =
            (0u16, 0u16, 0u16, rows as u16);
        let model_last = |n: u16, i: u16, st: u16| i == 0 && n >= st;
        // With 0 rows the state starts terminal.
        let mut finals = 0u32;
        for _ in 0..100_000 {
            match next_rand() % 4 {
                0 => {
                    let got = j.issue();
                    if model_next < model_stop && model_inflight < u16::MAX {
                        assert_eq!(got, Some(model_next));
                        model_next += 1;
                        model_inflight += 1;
                    } else {
                        assert_eq!(got, None);
                    }
                }
                1 => {
                    if model_inflight > 0 {
                        let e = j.settle();
                        model_inflight -= 1;
                        model_done = model_done.wrapping_add(1);
                        if model_last(model_next, model_inflight, model_stop) {
                            assert_eq!(e, Edge::Final);
                            finals += 1;
                        } else {
                            assert_eq!(e, Edge::Open);
                        }
                    }
                }
                2 => {
                    let e = j.halt();
                    if model_next < model_stop {
                        model_stop = model_next;
                        if model_last(model_next, model_inflight, model_stop) {
                            assert_eq!(e, Edge::Final);
                            finals += 1;
                        } else {
                            assert_eq!(e, Edge::Open);
                        }
                    } else {
                        assert_eq!(e, Edge::Open);
                    }
                }
                _ => {
                    let w = j.word();
                    assert_eq!(
                        (w.next, w.inflight, w.done, w.stop),
                        (model_next, model_inflight, model_done, model_stop)
                    );
                }
            }
        }
        // The terminal state is only reachable once; every Final is a real
        // transition into it. Verify final state consistency.
        let w = j.word();
        assert_eq!(w.next, model_next);
        assert_eq!(w.stop, model_stop);
        assert_eq!(w.inflight, 0);
        if rows == 0 {
            assert_eq!(finals, 0);
            assert!(j.is_terminal());
        }
    }
}

#[cfg(not(loom))]
#[test]
fn dp03_u1_edges_and_single_winner() {
    let j = JobState::new(3);
    assert_eq!(j.issue(), Some(0));
    assert_eq!(j.issue(), Some(1));
    assert_eq!(j.issue(), Some(2));
    assert_eq!(j.issue(), None);
    assert_eq!(j.halt(), Edge::Open); // next == stop, no-op
    assert_eq!(j.settle(), Edge::Open);
    assert_eq!(j.settle(), Edge::Open);
    assert_eq!(j.settle(), Edge::Final);
    // Once terminal, halt and settle do nothing.
    assert_eq!(j.halt(), Edge::Open);
    assert!(j.is_terminal());

    // Halt before any issue: immediately final.
    let j2 = JobState::new(4);
    assert_eq!(j2.halt(), Edge::Final);
    assert_eq!(j2.issue(), None);

    // Word layout: next=0xC, inflight=0xB, done=0xA, stop=0x9.
    let w = Word {
        next: 0xC,
        inflight: 0xB,
        done: 0xA,
        stop: 0x9,
    };
    let v: u64 = w.into();
    assert_eq!(v, 0x000C_000B_000A_0009);
    assert_eq!(Word::from(v), w);
}

#[cfg(loom)]
fn run_model() {
    use crate::shim::thread;
    use std::sync::Arc;
    loom::model(|| {
        let st = Arc::new(JobState::new(1));
        let slots: Arc<Vec<crate::shim::UnsafeCell<u8>>> = Arc::new(
            (0..1)
                .map(|_| crate::shim::UnsafeCell::new(0))
                .collect::<Vec<_>>(),
        );
        let pubs = Arc::new(crate::shim::atomic::AtomicUsize::new(0));
        let mut hs = Vec::new();
        for _ in 0..2 {
            let st = st.clone();
            let slots = slots.clone();
            let pubs = pubs.clone();
            hs.push(thread::spawn(move || loop {
                let r = match st.issue() {
                    Some(r) => r,
                    None => break,
                };
                slots[r as usize].with_mut(|p| unsafe { *p = 1 });
                if st.settle() == Edge::Final {
                    let stop = st.word().stop as usize;
                    for s in slots.iter().take(stop) {
                        s.with(|p| unsafe {
                            assert_eq!(*p, 1);
                        });
                    }
                    pubs.fetch_add(1, crate::shim::atomic::Ordering::SeqCst);
                }
            }));
        }
        {
            let st = st.clone();
            let slots = slots.clone();
            let pubs = pubs.clone();
            hs.push(thread::spawn(move || {
                if st.halt() == Edge::Final {
                    // A halt can close a prefix before all rows were issued;
                    // every row up to stop must have been written.
                    let stop = st.word().stop as usize;
                    for s in slots.iter().take(stop) {
                        s.with(|p| unsafe {
                            assert_eq!(*p, 1);
                        });
                    }
                    pubs.fetch_add(1, crate::shim::atomic::Ordering::SeqCst);
                }
            }));
        }
        for h in hs {
            h.join().unwrap();
        }
        assert_eq!(pubs.load(crate::shim::atomic::Ordering::SeqCst), 1);
    });
}

#[cfg(loom)]
#[test]
fn dp03_l1_loom_one_publisher() {
    run_model();
}
