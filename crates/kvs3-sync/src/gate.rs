//! Fleet GET/PUT permit gate (DP-07).
//!
//! A single lock plus FIFO waiter queue; only the queue head can take a permit
//! when `in_use < limit`. Lowering the limit never revokes permits already
//! handed out: they drain as guards drop.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use crate::lock::Lock;

struct St {
    limit: u32,
    in_use: u32,
    next_id: u64,
    q: VecDeque<(u64, Waker)>,
}

impl St {
    fn kick(&self) -> Option<Waker> {
        if self.in_use < self.limit {
            self.q.front().map(|e| e.1.clone())
        } else {
            None
        }
    }
}

fn wake(w: Option<Waker>) {
    if let Some(w) = w {
        w.wake();
    }
}

pub struct PermitGate {
    st: Lock<St>,
}

impl PermitGate {
    pub fn new(limit: u32) -> Self {
        Self {
            st: Lock::new(St {
                limit,
                in_use: 0,
                next_id: 1,
                q: VecDeque::new(),
            }),
        }
    }

    pub fn acquire(&self) -> Acquire<'_> {
        Acquire {
            gate: self,
            id: None,
        }
    }

    pub fn set_limit(&self, n: u32) {
        let w = {
            let mut s = self.st.lock();
            s.limit = n;
            s.kick()
        };
        wake(w);
    }

    /// Upper bound on permits currently held, reported to kvcat.
    pub fn held(&self) -> u32 {
        let s = self.st.lock();
        s.limit.max(s.in_use)
    }

    pub fn limit(&self) -> u32 {
        self.st.lock().limit
    }

    pub fn in_use(&self) -> u32 {
        self.st.lock().in_use
    }

    pub fn waiting(&self) -> usize {
        self.st.lock().q.len()
    }
}

pub struct GateGuard<'a> {
    gate: &'a PermitGate,
}

impl Drop for GateGuard<'_> {
    fn drop(&mut self) {
        let w = {
            let mut s = self.gate.st.lock();
            s.in_use = s.in_use.saturating_sub(1);
            s.kick()
        };
        wake(w);
    }
}

pub struct Acquire<'a> {
    gate: &'a PermitGate,
    id: Option<u64>,
}

impl<'a> Future for Acquire<'a> {
    type Output = GateGuard<'a>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<GateGuard<'a>> {
        let gate = self.gate;
        let mut s = gate.st.lock();
        let head = match self.id {
            None => s.q.is_empty(),
            Some(id) => s.q.front().is_some_and(|e| e.0 == id),
        };
        if head && s.in_use < s.limit {
            if self.id.take().is_some() {
                s.q.pop_front();
            }
            s.in_use += 1;
            let w = s.kick();
            drop(s);
            wake(w);
            return Poll::Ready(GateGuard { gate });
        }
        if let Some(id) = self.id {
            if let Some(e) = s.q.iter_mut().find(|e| e.0 == id) {
                e.1.clone_from(cx.waker());
            }
        } else {
            let id = s.next_id;
            s.next_id = s.next_id.wrapping_add(1);
            s.q.push_back((id, cx.waker().clone()));
            self.id = Some(id);
        }
        Poll::Pending
    }
}

impl Drop for Acquire<'_> {
    fn drop(&mut self) {
        let Some(id) = self.id else {
            return;
        };
        let w = {
            let mut s = self.gate.st.lock();
            s.q.retain(|e| e.0 != id);
            s.kick()
        };
        wake(w);
    }
}
