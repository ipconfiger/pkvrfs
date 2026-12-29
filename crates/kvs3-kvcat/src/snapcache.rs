//! Change log and fuzzy snapshot support (CP-04).

use std::collections::VecDeque;
use std::sync::Arc;

use kvs3_common::proto::Delta;

#[derive(Debug, Clone, Default)]
pub struct ChangeLog {
    pub q: VecDeque<(u64, u64, Arc<Delta>)>,
    pub floor: u64,
    pub cum: u64,
    pub cap_changes: u64,
}

impl ChangeLog {
    pub fn new(cap_changes: u64) -> Self {
        Self {
            q: VecDeque::new(),
            floor: 0,
            cum: 0,
            cap_changes: cap_changes.max(1),
        }
    }

    pub fn push(&mut self, seq: u64, d: Delta) {
        let changes = (d.adds.len() + d.removes.len()) as u64;
        self.cum = self.cum.saturating_add(changes);
        self.q.push_back((seq, self.cum, Arc::new(d)));
        let max_entries = self.cap_changes.saturating_mul(4).max(1);
        while self.q.len() > 1 {
            let (front_seq, front_cum, front_d) = self.q.front().unwrap();
            let front_changes = (front_d.adds.len() + front_d.removes.len()) as u64;
            let retained = self
                .cum
                .saturating_sub(front_cum.saturating_sub(front_changes));
            let over_changes = retained > self.cap_changes;
            let over_entries = self.q.len() as u64 > max_entries;
            if over_changes || over_entries {
                let s = *front_seq;
                self.q.pop_front();
                self.floor = self.floor.max(s);
            } else {
                break;
            }
        }
    }

    pub fn reset(&mut self, seq: u64) -> VecDeque<(u64, u64, Arc<Delta>)> {
        self.floor = seq;
        self.cum = 0;
        std::mem::take(&mut self.q)
    }

    pub fn covers(&self, seq: u64) -> bool {
        seq >= self.floor
    }

    pub fn slice(&self, since: u64, max: usize) -> Vec<Arc<Delta>> {
        let mut out = Vec::new();
        for (seq, _, d) in &self.q {
            if *seq > since {
                out.push(d.clone());
                if max > 0 && out.len() >= max {
                    break;
                }
            }
        }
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
#[path = "tests/snapcache.rs"]
mod tests;
