//! Two-generation bounded frontier counter table and immediate report outbox
//! (DP-02). Keyed by the raw 36-byte offload key; has its own lock so
//! note_frontier* and frontier_count never touch the engine control lock.

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kvs3_common::key::parse_key_id;
use kvs3_common::proto::{FrontierCount, FrontierReport, ReportRequest};
use kvs3_common::xxh3::xxh3_u64;

use crate::metrics::EngineMetrics;
use crate::{get_kvcat, mono_now_ms, with_key_id, EngineInner};

pub(crate) const GEN_CAP: usize = 65_536;
const TTL_MIN: u32 = 360;
pub(crate) const FRONTIER_OUTBOX_CAP: usize = 4096;
pub(crate) const FRONTIER_BATCH_MAX: usize = 512;
const FRONTIER_REPORT_EXPIRY: Duration = Duration::from_secs(10);
const FRONTIER_REPORT_TIMEOUT: Duration = Duration::from_secs(2);
const FRONTIER_RETRY_SLEEP: Duration = Duration::from_millis(500);
const FRONTIER_MERGE_SLEEP: Duration = Duration::from_millis(5);
const FRONTIER_TTL_S: u64 = 360 * 60;

#[derive(Clone, Copy, Default)]
struct Ent {
    req: u32,
    seen_min: u32,
    local: u8,
    remote: u8,
}

/// Hasher that takes the first 8 bytes of the key (already a hash digest) as
/// the map hash. Handles both bulk write() and per-byte Hash impls.
#[derive(Default)]
pub(crate) struct IdHasher {
    buf: [u8; 8],
    len: u8,
}

impl IdHasher {
    #[inline]
    fn push(&mut self, b: u8) {
        let i = self.len as usize;
        if i < 8 {
            self.buf[i] = b;
            self.len += 1;
        }
    }
}

impl Hasher for IdHasher {
    #[inline]
    fn finish(&self) -> u64 {
        u64::from_le_bytes(self.buf)
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.push(b);
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.push(i);
    }

    #[inline]
    fn write_usize(&mut self, _i: usize) {
        // Slice/array Hash writes a length prefix via write_usize; it is not
        // part of the 8-byte key hash.
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct IdBuild;

impl BuildHasher for IdBuild {
    type Hasher = IdHasher;

    #[inline]
    fn build_hasher(&self) -> IdHasher {
        IdHasher::default()
    }
}

type Map = HashMap<[u8; 36], Ent, IdBuild>;

pub(crate) struct FrontierTable {
    cur: Map,
    prev: Map,
}

impl FrontierTable {
    pub(crate) fn new() -> Self {
        Self {
            cur: Map::with_capacity_and_hasher(GEN_CAP, IdBuild),
            prev: Map::with_capacity_and_hasher(GEN_CAP, IdBuild),
        }
    }

    fn touch(&mut self, k: &[u8; 36], now: u32) -> &mut Ent {
        if !self.cur.contains_key(k) {
            let old = self.prev.remove(k);
            if self.cur.len() >= GEN_CAP {
                std::mem::swap(&mut self.cur, &mut self.prev);
                self.cur.clear();
            }
            self.cur.insert(*k, old.unwrap_or_default());
        }
        let e = self.cur.get_mut(k).expect("inserted above");
        if now.saturating_sub(e.seen_min) > TTL_MIN {
            *e = Ent::default();
        }
        e.seen_min = now;
        e
    }

    /// Record one local sighting. Only distinct request hashes count, saturated at 2.
    pub(crate) fn note(&mut self, k: &[u8; 36], req: u32, now: u32) -> u8 {
        let e = self.touch(k, now);
        match e.local {
            0 => {
                e.local = 1;
                e.req = req;
            }
            1 if e.req != req => e.local = 2,
            _ => {}
        }
        e.local.max(e.remote)
    }

    pub(crate) fn receipt(&mut self, k: &[u8; 36], count: u32, now: u32) {
        let e = self.touch(k, now);
        e.remote = e.remote.max(count.min(2) as u8);
    }

    pub(crate) fn count(&self, k: &[u8; 36], now: u32) -> u8 {
        let e = match self.cur.get(k) {
            Some(e) => Some(e),
            None => self.prev.get(k),
        };
        match e {
            Some(e) if now.saturating_sub(e.seen_min) <= TTL_MIN => e.local.max(e.remote),
            _ => 0,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.cur.len() + self.prev.len()
    }

    pub(crate) fn clear(&mut self) {
        self.cur.clear();
        self.prev.clear();
    }
}

#[derive(Clone)]
pub(crate) struct FrontierEntry {
    pub key: [u8; 36],
    pub req: u32,
    pub at: Instant,
}

struct FrontierInner {
    table: FrontierTable,
    outbox: VecDeque<FrontierEntry>,
}

pub(crate) struct FrontierState {
    inner: Mutex<FrontierInner>,
    wake: tokio::sync::Notify,
}

impl FrontierState {
    pub(crate) fn new() -> Self {
        Self {
            inner: Mutex::new(FrontierInner {
                table: FrontierTable::new(),
                outbox: VecDeque::new(),
            }),
            wake: tokio::sync::Notify::new(),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.inner.lock().unwrap().table.len()
    }

    pub(crate) fn clear(&self, metrics: &EngineMetrics) {
        let mut g = self.inner.lock().unwrap();
        g.table.clear();
        g.outbox.clear();
        metrics.frontier_len.store(0, Ordering::Relaxed);
    }

    pub(crate) fn note(&self, key: &[u8; 36], req_tag: &str, metrics: &EngineMetrics) -> u8 {
        let req = xxh3_u64(req_tag.as_bytes()) as u32;
        let now_min = (mono_now_ms() / 60_000) as u32;
        let count = {
            let mut g = self.inner.lock().unwrap();
            let count = g.table.note(key, req, now_min);
            metrics
                .frontier_len
                .store(g.table.len() as u64, Ordering::Relaxed);
            if g.outbox.len() < FRONTIER_OUTBOX_CAP {
                g.outbox.push_back(FrontierEntry {
                    key: *key,
                    req,
                    at: Instant::now(),
                });
            } else {
                metrics.frontier_dropped.fetch_add(1, Ordering::Relaxed);
            }
            count
        };
        self.wake.notify_one();
        count
    }

    pub(crate) fn receipt(&self, key: &[u8; 36], count: u32, metrics: &EngineMetrics) {
        let now_min = (mono_now_ms() / 60_000) as u32;
        let mut g = self.inner.lock().unwrap();
        g.table.receipt(key, count, now_min);
        metrics
            .frontier_len
            .store(g.table.len() as u64, Ordering::Relaxed);
    }

    pub(crate) fn count(&self, key: &[u8; 36]) -> u32 {
        let now_min = (mono_now_ms() / 60_000) as u32;
        let g = self.inner.lock().unwrap();
        g.table.count(key, now_min) as u32
    }

    pub(crate) fn take(
        &self,
        max: usize,
        ttl: Duration,
        metrics: &EngineMetrics,
    ) -> Vec<FrontierEntry> {
        let mut g = self.inner.lock().unwrap();
        let mut batch = Vec::new();
        while batch.len() < max {
            let Some(e) = g.outbox.pop_front() else {
                break;
            };
            if e.at.elapsed() > ttl {
                metrics.frontier_dropped.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            batch.push(e);
        }
        batch
    }

    pub(crate) fn requeue(&self, batch: Vec<FrontierEntry>, metrics: &EngineMetrics) {
        let mut g = self.inner.lock().unwrap();
        for e in batch.into_iter().rev() {
            if e.at.elapsed() > FRONTIER_REPORT_EXPIRY || g.outbox.len() >= FRONTIER_OUTBOX_CAP {
                metrics.frontier_dropped.fetch_add(1, Ordering::Relaxed);
            } else {
                g.outbox.push_front(e);
            }
        }
    }

    pub(crate) fn has_more(&self) -> bool {
        !self.inner.lock().unwrap().outbox.is_empty()
    }

    pub(crate) fn apply(&self, counts: Vec<FrontierCount>, metrics: &EngineMetrics) {
        for c in counts {
            if let Some(raw) = kid_to_raw36(&c.key) {
                self.receipt(&raw, c.count, metrics);
            }
        }
    }

    pub(crate) fn wake_one(&self) {
        self.wake.notify_one();
    }

    pub(crate) async fn notified(&self) {
        self.wake.notified().await;
    }
}

pub(crate) fn kid_to_raw36(kid: &str) -> Option<[u8; 36]> {
    let ok = parse_key_id(kid).ok()?;
    if ok.block_hash.len() != 32 {
        return None;
    }
    let mut out = [0u8; 36];
    out[..32].copy_from_slice(&ok.block_hash);
    out[32..].copy_from_slice(&ok.group_idx.to_be_bytes());
    Some(out)
}

pub(crate) fn raw36(key: &[u8]) -> Option<[u8; 36]> {
    if key.len() != 36 {
        return None;
    }
    let mut out = [0u8; 36];
    out.copy_from_slice(key);
    Some(out)
}

async fn report_frontier(
    inner: &Arc<EngineInner>,
    batch: &[FrontierEntry],
) -> Result<Vec<FrontierCount>, String> {
    let frontier: Vec<FrontierReport> = batch
        .iter()
        .filter_map(|e| {
            with_key_id(&e.key, |kid| FrontierReport {
                key: kid.to_string(),
                req: format!("{:08x}", e.req),
            })
        })
        .collect();
    if frontier.is_empty() {
        return Ok(Vec::new());
    }
    let kvcat = get_kvcat(inner)?;
    let ns_id = inner.current_ns_id();
    let req = ReportRequest {
        instance: inner.cfg.instance_id.clone(),
        frontier,
        ..Default::default()
    };
    let resp = kvcat.report(&ns_id, &req).await?;
    Ok(resp.frontier_counts)
}

pub(crate) async fn frontier_loop(inner: Arc<EngineInner>) {
    loop {
        inner.frontier.notified().await;
        if inner.closed.load(Ordering::Relaxed) {
            return;
        }
        tokio::time::sleep(FRONTIER_MERGE_SLEEP).await;
        let batch = inner
            .frontier
            .take(FRONTIER_BATCH_MAX, FRONTIER_REPORT_EXPIRY, &inner.metrics);
        if batch.is_empty() {
            continue;
        }
        let ns_id = inner.current_ns_id();
        let generation = inner.current_generation();
        let started = Instant::now();
        match tokio::time::timeout(FRONTIER_REPORT_TIMEOUT, report_frontier(&inner, &batch)).await {
            Ok(Ok(counts)) => {
                inner
                    .metrics
                    .frontier_rtt_us
                    .store(started.elapsed().as_micros() as u64, Ordering::Relaxed);
                if inner.current_ns_id() == ns_id && inner.current_generation() == generation {
                    inner.frontier.apply(counts, &inner.metrics);
                }
            }
            _ => {
                inner.frontier.requeue(batch, &inner.metrics);
                tokio::time::sleep(FRONTIER_RETRY_SLEEP).await;
            }
        }
        if inner.frontier.has_more() {
            inner.frontier.wake_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::BuildHasher;

    fn k(i: u32) -> [u8; 36] {
        let mut out = [0u8; 36];
        out[..4].copy_from_slice(&i.to_le_bytes());
        for (j, v) in out.iter_mut().enumerate().take(32).skip(4) {
            *v = (i as u8).wrapping_add(j as u8);
        }
        out[32..].copy_from_slice(&i.to_be_bytes());
        out
    }

    #[test]
    fn ent_is_12_bytes() {
        assert_eq!(std::mem::size_of::<Ent>(), 12);
    }

    #[test]
    fn dp02_u1_beyond_4096_distinct_keys() {
        let mut t = FrontierTable::new();
        let now = 10u32;
        for i in 0..4096u32 {
            assert_eq!(t.note(&k(i), 1, now), 1);
        }
        let target = k(4097);
        assert_eq!(t.note(&target, 1, now), 1);
        assert_eq!(t.note(&target, 2, now), 2);
        assert_eq!(t.count(&target, now), 2);
    }

    #[test]
    fn dp02_u2_repeat_generation_and_ttl() {
        let mut t = FrontierTable::new();
        let now = 5u32;
        let target = k(7);
        for _ in 0..100 {
            assert_eq!(t.note(&target, 42, now), 1);
        }
        for i in 1000..(1000 + GEN_CAP as u32) {
            t.note(&k(i), 1, now);
        }
        // Rotated into previous generation, still visible.
        assert_eq!(t.count(&target, now), 1);
        assert_eq!(t.count(&target, now + TTL_MIN + 1), 0);
    }

    #[test]
    fn receipt_marks_remote_count() {
        let mut t = FrontierTable::new();
        let key = k(9);
        t.receipt(&key, 1, 1);
        assert_eq!(t.count(&key, 1), 1);
        t.receipt(&key, 9, 1);
        assert_eq!(t.count(&key, 1), 2);
    }

    #[test]
    fn id_builder_takes_first_eight_bytes() {
        let key = k(3);
        let expect = u64::from_le_bytes(key[..8].try_into().unwrap());
        assert_eq!(IdBuild.hash_one(key), expect);
    }
}
