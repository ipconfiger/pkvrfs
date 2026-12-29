//! Publish replay ring (AV-07 §5).

use std::collections::VecDeque;

use kvs3_common::proto::ObjMeta;

#[derive(Debug, Clone)]
pub struct Acked {
    pub ns: String,
    pub tl: u64,
    pub seq: u64,
    pub meta: ObjMeta,
}

#[derive(Debug, Clone, Default)]
pub struct ReplayRing {
    pub q: VecDeque<Acked>,
    pub dropped: u64,
    pub cap: usize,
}

impl ReplayRing {
    pub fn new(cap: usize) -> Self {
        Self {
            q: VecDeque::new(),
            dropped: 0,
            cap: cap.max(1),
        }
    }

    pub fn on_ack(&mut self, ns: &str, tl: u64, seq: u64, objs: &[ObjMeta]) {
        for m in objs {
            if self.q.len() >= self.cap {
                self.q.pop_front();
                self.dropped += 1;
            }
            self.q.push_back(Acked {
                ns: ns.to_string(),
                tl,
                seq,
                meta: m.clone(),
            });
        }
    }

    pub fn on_durable(&mut self, ns: &str, tl: u64, durable_seq: u64) {
        self.q
            .retain(|a| !(a.ns == ns && a.tl == tl && a.seq <= durable_seq));
    }

    pub fn on_timeline(&mut self, ns: &str, new_tl: u64, fork_seq: u64) -> Vec<ObjMeta> {
        let mut out = Vec::new();
        let mut keep = VecDeque::new();
        while let Some(a) = self.q.pop_front() {
            if a.ns == ns && a.tl < new_tl {
                if a.seq > fork_seq {
                    out.push(a.meta);
                }
            } else {
                keep.push_back(a);
            }
        }
        self.q = keep;
        out
    }

    pub fn len(&self) -> usize {
        self.q.len()
    }

    pub fn is_empty(&self) -> bool {
        self.q.is_empty()
    }
}

#[cfg(test)]
#[path = "tests/replay.rs"]
mod tests;
