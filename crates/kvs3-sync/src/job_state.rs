//! Packed read-job state word (DP-03).
//!
//! Bits high to low: `next:16 | inflight:16 | done:16 | stop:16`.
//! The terminal state (`inflight == 0 && next >= stop`) is absorbing, so
//! exactly one CAS can cross into it; that caller owns completion publication
//! and therefore sees all prior row writes (AcqRel).

use crate::shim::atomic::{AtomicU64, Ordering};

pub const MAX_ROWS: usize = u16::MAX as usize;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Word {
    pub next: u16,
    pub inflight: u16,
    pub done: u16,
    pub stop: u16,
}

impl Word {
    pub fn last(self) -> bool {
        self.inflight == 0 && self.next >= self.stop
    }
}

impl From<Word> for u64 {
    fn from(w: Word) -> u64 {
        ((w.next as u64) << 48)
            | ((w.inflight as u64) << 32)
            | ((w.done as u64) << 16)
            | (w.stop as u64)
    }
}

impl From<u64> for Word {
    fn from(v: u64) -> Word {
        Word {
            next: (v >> 48) as u16,
            inflight: ((v >> 32) & 0xffff) as u16,
            done: ((v >> 16) & 0xffff) as u16,
            stop: (v & 0xffff) as u16,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Edge {
    Open,
    Final,
}

pub struct JobState(AtomicU64);

impl JobState {
    pub fn new(rows: usize) -> Self {
        let n = rows.min(u16::MAX as usize) as u16;
        Self(AtomicU64::new(
            Word {
                next: 0,
                inflight: 0,
                done: 0,
                stop: n,
            }
            .into(),
        ))
    }

    pub fn word(&self) -> Word {
        Word::from(self.0.load(Ordering::Acquire))
    }

    fn step(&self, f: impl Fn(Word) -> Option<Word>) -> Option<(Word, Word)> {
        let mut cur = self.0.load(Ordering::Acquire);
        loop {
            let old = Word::from(cur);
            let new = f(old)?;
            match self
                .0
                .compare_exchange_weak(cur, new.into(), Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return Some((old, new)),
                Err(c) => cur = c,
            }
        }
    }

    /// Claim the next row index for dispatch. Returns None when stop was reached.
    pub fn issue(&self) -> Option<u16> {
        self.step(|w| {
            if w.next < w.stop && w.inflight < u16::MAX {
                Some(Word {
                    next: w.next + 1,
                    inflight: w.inflight + 1,
                    ..w
                })
            } else {
                None
            }
        })
        .map(|(old, _)| old.next)
    }

    /// Settle one in-flight row. Returns Final when this operation made the
    /// job terminal; the caller must publish the completion item exactly once.
    pub fn settle(&self) -> Edge {
        let (_, n) = self
            .step(|w| {
                if w.inflight == 0 {
                    None
                } else {
                    Some(Word {
                        inflight: w.inflight - 1,
                        done: w.done.wrapping_add(1),
                        ..w
                    })
                }
            })
            .expect("settle without in-flight row");
        if n.last() {
            Edge::Final
        } else {
            Edge::Open
        }
    }

    /// Stop issuing further rows: stop drops to next. No-op (Open) when there
    /// is nothing left to issue, so completion cannot be published twice.
    pub fn halt(&self) -> Edge {
        match self.step(|w| {
            if w.next < w.stop {
                Some(Word { stop: w.next, ..w })
            } else {
                None
            }
        }) {
            Some((_, n)) if n.last() => Edge::Final,
            _ => Edge::Open,
        }
    }

    pub fn is_terminal(&self) -> bool {
        self.word().last()
    }
}
