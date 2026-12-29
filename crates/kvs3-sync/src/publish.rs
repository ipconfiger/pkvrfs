//! O(1) bounded publish queue with same-key replacement (DP-15).
//!
//! Keyed by `K`; a later push for the same key replaces the value in place.
//! `pop_batch` removes from the head; `requeue` puts a failed older batch back
//! at the front without overwriting newer values already queued.

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, Hash};
use std::sync::Arc;

pub struct PublishQueue<K, V, S> {
    q: VecDeque<(K, V)>,
    idx: HashMap<K, u64, S>,
    head: u64,
    cap: usize,
    ns: Arc<str>,
}

impl<K: Hash + Eq + Clone, V, S: BuildHasher + Default> PublishQueue<K, V, S> {
    pub fn new(cap: usize, ns: impl Into<Arc<str>>) -> Self {
        Self {
            q: VecDeque::new(),
            idx: HashMap::default(),
            head: 1u64 << 63,
            cap,
            ns: ns.into(),
        }
    }

    pub fn ns(&self) -> &Arc<str> {
        &self.ns
    }

    pub fn len(&self) -> usize {
        self.q.len()
    }

    pub fn is_empty(&self) -> bool {
        self.q.is_empty()
    }

    pub fn clear(&mut self) {
        self.q.clear();
        self.idx.clear();
        self.head = 1u64 << 63;
    }

    /// Same-key entries replace the queued value (newest wins). Returns false
    /// when the queue is at capacity and the key is not already present.
    pub fn push(&mut self, k: K, m: V) -> bool {
        if let Some(&a) = self.idx.get(&k) {
            self.q[(a - self.head) as usize].1 = m;
            return true;
        }
        if self.q.len() >= self.cap {
            return false;
        }
        self.idx.insert(k.clone(), self.head + self.q.len() as u64);
        self.q.push_back((k, m));
        true
    }

    /// Pop up to `max` entries or `bytes` estimated size (always at least one
    /// if the queue is non-empty).
    pub fn pop_batch(
        &mut self,
        max: usize,
        size: impl Fn(&V) -> usize,
        bytes: usize,
    ) -> Vec<(K, V)> {
        let mut out = Vec::new();
        let mut used = 0usize;
        while out.len() < max && !self.q.is_empty() {
            let est = size(&self.q.front().unwrap().1);
            if !out.is_empty() && used + est > bytes {
                break;
            }
            used += est;
            let (k, v) = self.q.pop_front().unwrap();
            self.head += 1;
            self.idx.remove(&k);
            out.push((k, v));
        }
        out
    }

    /// Failed batch is older than anything currently queued: entries whose key
    /// already has a newer value are discarded, the rest go back to the front
    /// in their original order.
    pub fn requeue(&mut self, batch: Vec<(K, V)>) -> Vec<(K, V)> {
        let mut dropped = Vec::new();
        for (k, m) in batch.into_iter().rev() {
            if self.idx.contains_key(&k) {
                continue;
            }
            if self.q.len() >= self.cap {
                dropped.push((k, m));
                continue;
            }
            self.head -= 1;
            self.idx.insert(k.clone(), self.head);
            self.q.push_front((k, m));
        }
        dropped
    }

    pub fn contains(&self, k: &K) -> bool {
        self.idx.contains_key(k)
    }

    /// Iterate queued pairs in FIFO order (diagnostics/tests).
    pub fn iter(&self) -> impl Iterator<Item = &(K, V)> {
        self.q.iter()
    }

    /// Peek one queued pair by queue position (diagnostics/tests).
    pub fn get(&self, index: usize) -> Option<&(K, V)> {
        self.q.get(index)
    }

    /// Remove and return all entries in FIFO order.
    pub fn drain_all(&mut self) -> Vec<(K, V)> {
        let out: Vec<(K, V)> = self.q.drain(..).collect();
        self.head = self.head.saturating_add(out.len() as u64);
        self.idx.clear();
        out
    }
}
