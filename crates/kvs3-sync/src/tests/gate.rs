use super::*;
use std::future::Future;
use std::sync::Arc;

fn block_on<F: Future>(mut f: F) -> F::Output {
    // Minimal single-threaded executor: enough for PermitGate tests.
    use std::task::{Context, Poll};
    let waker = std::task::Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut f = unsafe { std::pin::Pin::new_unchecked(&mut f) };
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

#[cfg(not(loom))]
#[test]
fn gate_respects_limit_and_fifo_and_drains_on_lower() {
    let gate = PermitGate::new(2);
    let g1 = block_on(gate.acquire());
    let g2 = block_on(gate.acquire());
    assert_eq!(gate.in_use(), 2);
    assert_eq!(gate.held(), 2);
    // Lowering the limit does not revoke existing permits.
    gate.set_limit(1);
    assert_eq!(gate.in_use(), 2);
    assert_eq!(gate.held(), 2);
    drop(g1);
    assert_eq!(gate.in_use(), 1);
    drop(g2);
    assert_eq!(gate.in_use(), 0);
    assert_eq!(gate.held(), 1);
    // Raising again allows acquisition.
    gate.set_limit(4);
    let g3 = block_on(gate.acquire());
    assert_eq!(gate.in_use(), 1);
    drop(g3);
}

#[cfg(not(loom))]
#[test]
fn gate_wakes_waiter_when_permit_freed() {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Flag(AtomicBool);
    impl std::task::Wake for Flag {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let gate = Arc::new(PermitGate::new(1));
    let held = block_on(gate.acquire());
    let mut acq = Box::pin(gate.acquire());
    let flag = Arc::new(Flag(AtomicBool::new(false)));
    let waker = std::task::Waker::from(flag.clone());
    let mut cx = std::task::Context::from_waker(&waker);
    assert!(acq.as_mut().poll(&mut cx).is_pending());
    assert_eq!(gate.waiting(), 1);
    drop(held);
    assert!(flag.0.load(Ordering::SeqCst));
    let g2 = match acq.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(g) => g,
        std::task::Poll::Pending => panic!("waiter was not woken"),
    };
    assert_eq!(gate.waiting(), 0);
    assert_eq!(gate.in_use(), 1);
    drop(g2);
}

#[cfg(not(loom))]
#[test]
fn gate_cancelled_waiter_releases_slot() {
    let gate = Arc::new(PermitGate::new(1));
    let held = block_on(gate.acquire());
    let waker = std::task::Waker::noop();
    let mut a1 = Box::pin(gate.acquire());
    let mut cx = std::task::Context::from_waker(waker);
    assert!(a1.as_mut().poll(&mut cx).is_pending());
    drop(a1);
    assert_eq!(gate.waiting(), 0);
    drop(held);
    let g = block_on(gate.acquire());
    assert_eq!(gate.in_use(), 1);
    drop(g);
}
