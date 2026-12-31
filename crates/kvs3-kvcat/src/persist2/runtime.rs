//! v2 persistence runtime: journal, WAL flush, checkpoint shards, MANIFEST,
//! recovery, shadow diff and v1 export (CP-10/CP-11).

use std::collections::BTreeMap;
use std::sync::Arc;

use kvs3_common::s3::{CallOpts, CondPut, ObjectStore};

use super::codec::{self, CkptHeader};
use super::format::{
    load_manifest, store_manifest, Manifest, ObjRec, ShardRec, FLAG_RECHECK, FLAG_SEG_REF,
    FLAG_UNREVIVABLE, HISTORY_MAX, STATE_DELETING, STATE_GHOST, STATE_PRESENT, STATE_TOMB,
};
use super::io::{Append, FrozenSeg, NsIo, WalEnd};
use super::wal::{
    WalHeader, WalRecord, REC_DEL_INTENT, REC_DESCRIPTOR, REC_FENCE, REC_HEAT, REC_PLACE,
    REC_PURGE, REC_PUT, REC_RESET, REC_SEG_NEW, REC_TOMB,
};
use crate::state::{Class, Durability, NsState, Obj, ObjState};

const SHARDS: usize = 256;

/// Error classes returned by the v2 loader (CP-11 §5): transient errors keep
/// the namespace Loading/retrying; corruption is Failed (or recovered from a
/// previous generation).
#[derive(Debug, Clone)]
pub enum V2LoadError {
    NoManifest,
    Transient(String),
    Corrupt(String),
}

impl std::fmt::Display for V2LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            V2LoadError::NoManifest => f.write_str("no v2 MANIFEST"),
            V2LoadError::Transient(e) => write!(f, "transient: {e}"),
            V2LoadError::Corrupt(e) => write!(f, "corrupt: {e}"),
        }
    }
}

fn classify_store_error(e: &kvs3_common::s3::StoreError) -> V2LoadError {
    if super::io::is_transient_store_error(e) {
        V2LoadError::Transient(e.to_string())
    } else {
        V2LoadError::Corrupt(e.to_string())
    }
}

/// Rotate the retained previous-generation list (last 4 generations).
fn next_manifest_prev(prev: &[u64], old_gen: u64, new_gen: u64) -> Vec<u64> {
    let mut out: Vec<u64> = prev
        .iter()
        .copied()
        .filter(|g| *g != old_gen && *g != new_gen)
        .collect();
    if old_gen != new_gen {
        out.push(old_gen);
    }
    out.sort_unstable();
    if out.len() > 4 {
        let drop_n = out.len() - 4;
        out.drain(0..drop_n);
    }
    out
}

#[derive(Debug, Clone, Default)]
pub struct Journal {
    pub records: Vec<WalRecord>,
    pub bytes: usize,
    pub first_seq: u64,
    pub last_seq: u64,
}

impl Journal {
    pub fn push(&mut self, rec: WalRecord) {
        if self.records.is_empty() {
            self.first_seq = rec.seq;
        }
        self.last_seq = self.last_seq.max(rec.seq);
        self.bytes = self.bytes.saturating_add(rec.payload.len() + 20);
        self.records.push(rec);
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn take(&mut self) -> Vec<WalRecord> {
        self.first_seq = 0;
        self.last_seq = 0;
        self.bytes = 0;
        std::mem::take(&mut self.records)
    }

    pub fn should_flush(&self, elapsed_ms: u64) -> bool {
        !self.is_empty() && super::wal::should_flush(self.bytes, elapsed_ms)
    }
}

pub struct V2Runtime {
    pub io: NsIo,
    pub manifest: Manifest,
    pub etag: Option<String>,
    pub next_wal: u64,
    pub prev_crc: u32,
    pub nonce: u64,
}

impl V2Runtime {
    /// Open a namespace's v2 state, creating an empty MANIFEST when absent.
    pub async fn open(
        store: Arc<dyn ObjectStore>,
        meta_bucket: &str,
        bucket: &str,
        ns: &str,
        writer_epoch: u64,
        now_ms: u64,
        row_bytes: u64,
    ) -> Result<Self, String> {
        Self::open_with_role(
            store,
            meta_bucket,
            bucket,
            ns,
            writer_epoch,
            now_ms,
            row_bytes,
            "primary",
        )
        .await
    }

    /// Like `open`, but only applies `create_role` when creating a brand-new
    /// MANIFEST. Existing role is never rewritten here (CP-11 §8).
    #[allow(clippy::too_many_arguments)]
    pub async fn open_with_role(
        store: Arc<dyn ObjectStore>,
        meta_bucket: &str,
        bucket: &str,
        ns: &str,
        writer_epoch: u64,
        now_ms: u64,
        row_bytes: u64,
        create_role: &str,
    ) -> Result<Self, String> {
        let mut io = NsIo::new(store.clone(), meta_bucket, bucket, ns, writer_epoch, now_ms);
        io.nonce = now_ms.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (std::process::id() as u64);
        let nonce = io.nonce;
        let wal_prefix = format!("{}wal/", io.paths.v2_prefix());
        let max_existing = list_max_wal_id(&store, meta_bucket, &wal_prefix).await?;
        let next_after = max_existing.map(|m| m + 1).unwrap_or(1);
        let (manifest, etag) = match load_manifest(&store, meta_bucket, bucket, ns).await? {
            Some((m, e)) => (m, Some(e)),
            None => {
                // Try recovering from a retained MANIFEST copy.
                if let Some((m, e)) = load_latest_manifest_copy(&store, meta_bucket, &io).await? {
                    (m, Some(e))
                } else {
                    let mut m = Manifest {
                        bucket: bucket.to_string(),
                        ns: ns.to_string(),
                        row_bytes,
                        writer_epoch,
                        timeline: writer_epoch,
                        wal_floor: next_after,
                        shards: vec![ShardRec::default(); SHARDS],
                        written_at_ms: now_ms,
                        role: create_role.to_string(),
                        ..Manifest::default()
                    };
                    m.history.push(super::format::HistoryEntry {
                        t: writer_epoch,
                        f: 0,
                    });
                    let body = serde_json::to_vec(&m).map_err(|e| e.to_string())?;
                    match store_manifest(&store, meta_bucket, bucket, ns, &m, None).await {
                        Ok(CondPut::Written { etag }) => {
                            let _ = io.write_manifest_copy(m.generation, &body).await;
                            (m, Some(etag))
                        }
                        Ok(CondPut::Conflict) | Ok(CondPut::Missing) => {
                            let (m2, e2) = load_manifest(&store, meta_bucket, bucket, ns)
                                .await?
                                .ok_or("MANIFEST create conflict")?;
                            (m2, Some(e2))
                        }
                        Err(e) => {
                            let _ = body;
                            return Err(e);
                        }
                    }
                }
            }
        };
        let next_wal = manifest
            .wal_floor
            .max(max_existing.map(|m| m.saturating_add(1)).unwrap_or(1))
            .max(1);
        let prev_crc = match max_existing {
            Some(id) => {
                let key = io.paths.wal(id);
                let body = io
                    .get_bytes(&key)
                    .await
                    .map_err(|e| format!("WAL tail get {id}: {e}"))?
                    .ok_or_else(|| format!("WAL tail segment {id} missing after LIST"))?;
                match codec::decode_wal_body(&body) {
                    Ok((_, _, crc)) => crc,
                    Err(e) => {
                        // Corrupt tail is repairable by truncation/rewrite; it
                        // cannot provide a prev_crc chain, so restart the chain.
                        crate::logging::emit_auto(
                            "warn",
                            format!("WAL tail segment {id} undecodable ({e}); resetting prev_crc"),
                        );
                        0
                    }
                }
            }
            None => 0,
        };
        Ok(Self {
            io,
            manifest,
            etag,
            next_wal,
            prev_crc,
            nonce,
        })
    }

    pub fn key_id(&self) -> String {
        self.io.paths.ns.clone()
    }

    /// Flush a batch of WAL records as one frozen segment (`If-None-Match`).
    pub async fn append_wal(
        &mut self,
        records: &[WalRecord],
        now_ms: u64,
    ) -> Result<(u64, u32), String> {
        if records.is_empty() {
            return Ok((0, 0));
        }
        let first_seq = records.iter().map(|r| r.seq).min().unwrap_or(0);
        let last_seq = records.iter().map(|r| r.seq).max().unwrap_or(0);
        let hdr = WalHeader {
            format: 1,
            min_reader: 1,
            features: 0,
            writer_epoch: self.manifest.writer_epoch,
            wal_id: self.next_wal,
            first_seq,
            last_seq,
            nonce: self.nonce,
            prev_crc: self.prev_crc,
            records: records.len() as u32,
        };
        let (bytes, crc) = codec::encode_wal_body(&hdr, records)?;
        let seg = FrozenSeg {
            wal_id: self.next_wal,
            key: self.io.paths.wal(self.next_wal),
            bytes: bytes.into(),
            nonce: self.nonce,
            crc,
            first_seq,
            last_seq,
            writer_epoch: self.manifest.writer_epoch,
        };
        match self.io.append(&seg).await {
            Append::Durable => {
                let id = self.next_wal;
                self.next_wal += 1;
                self.prev_crc = crc;
                let _ = now_ms;
                Ok((id, crc))
            }
            Append::Occupied(h) => Err(format!(
                "WAL occupied at id {} by epoch {}",
                h.wal_id, h.writer_epoch
            )),
            Append::Unconfirmed => Err("WAL append unconfirmed".into()),
        }
    }

    /// Flush the journal buffer in <=4 MiB batches (group commit).
    pub async fn flush_journal(
        &mut self,
        journal: &mut Journal,
        now_ms: u64,
    ) -> Result<Vec<u64>, String> {
        let all = journal.take();
        if all.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut batch: Vec<WalRecord> = Vec::new();
        let mut bytes = 0usize;
        for rec in all {
            let sz = rec.payload.len() + 20;
            if !batch.is_empty() && bytes + sz > super::wal::WAL_FLUSH_BYTES {
                let (id, _) = self.append_wal(&batch, now_ms).await?;
                out.push(id);
                batch.clear();
                bytes = 0;
            }
            bytes += sz;
            batch.push(rec);
        }
        if !batch.is_empty() {
            let (id, _) = self.append_wal(&batch, now_ms).await?;
            out.push(id);
        }
        Ok(out)
    }

    /// Write and commit one checkpoint shard (256-shard rotation).
    pub async fn checkpoint_shard(
        &mut self,
        shard: u8,
        recs: &[ObjRec],
        base_seq: u64,
        now_ms: u64,
    ) -> Result<ShardRec, String> {
        let entry = self
            .checkpoint_shard_deferred(shard, recs, base_seq, now_ms)
            .await?;
        self.commit_manifest(now_ms).await?;
        Ok(entry)
    }

    /// Write one checkpoint shard and update the in-memory MANIFEST without a
    /// MANIFEST CAS; callers batch all shards then commit_manifest once.
    pub async fn checkpoint_shard_deferred(
        &mut self,
        shard: u8,
        recs: &[ObjRec],
        base_seq: u64,
        now_ms: u64,
    ) -> Result<ShardRec, String> {
        let hdr = CkptHeader {
            format: 1,
            min_reader: 1,
            features: 0,
            writer_epoch: self.manifest.writer_epoch,
            base_seq,
            count: 0,
            shard,
            rec_size: 0,
            ext_len: 0,
        };
        let ext = encode_rec_ext(recs);
        let (body, crc) = codec::encode_checkpoint(&hdr, recs, &ext)?;
        let key = self
            .io
            .paths
            .ckpt(shard, self.manifest.writer_epoch, base_seq);
        match self.io.put_new(&key, &body).await? {
            CondPut::Written { .. } => {}
            CondPut::Conflict | CondPut::Missing => {
                // Conflict means an earlier timed-out write took effect (key
                // includes epoch+base_seq). Verify readback matches; otherwise
                // treat as fatal for this attempt.
                if let Ok(Some(existing)) = self.io.get_bytes(&key).await {
                    if existing != body {
                        return Err(format!(
                            "checkpoint shard {shard} occupied with different bytes"
                        ));
                    }
                }
            }
        }
        let entry = ShardRec {
            e: self.manifest.writer_epoch,
            s: base_seq,
            n: recs.len() as u64,
            l: body.len() as u64,
            c: crc,
        };
        if self.manifest.shards.len() < SHARDS {
            self.manifest.shards.resize(SHARDS, ShardRec::default());
        }
        self.manifest.shards[shard as usize] = entry.clone();
        self.recompute_wal_floor();
        self.manifest.written_at_ms = now_ms;
        Ok(entry)
    }

    fn recompute_wal_floor(&mut self) {
        let min_s = self.manifest.shards.iter().map(|s| s.s).min().unwrap_or(0);
        if min_s > 0 {
            self.manifest.wal_floor = self.manifest.wal_floor.max(min_s + 1);
        }
    }

    /// Serialize a WAL buffer snapshot (consistent `last_seq`) for shadow diff.
    pub fn snapshot_digests(records: &BTreeMap<[u8; 36], ObjRec>) -> [u64; SHARDS] {
        let mut d = [0u64; SHARDS];
        for (k, r) in records {
            let h = objrec_hash(r);
            d[k[0] as usize] ^= h;
        }
        d
    }

    /// Update MANIFEST with a bounded conditional CAS. Pending mutations in
    /// self.manifest (new shard entries, role/epoch/history changes) are never
    /// discarded on conflict: the intended state is rebased onto the latest
    /// server manifest, preserving remote shard updates and history.
    pub async fn commit_manifest(&mut self, now_ms: u64) -> Result<(), String> {
        let mut pending = self.manifest.clone();
        let mut prev_list = pending.prev.clone();
        let mut base_gen = pending.generation;
        let mut etag = self.etag.clone();
        for _attempt in 0..4 {
            let mut next = pending.clone();
            next.generation = base_gen.saturating_add(1);
            next.prev = next_manifest_prev(&prev_list, base_gen, next.generation);
            next.written_at_ms = now_ms;
            if next.shards.len() < SHARDS {
                next.shards.resize(SHARDS, ShardRec::default());
            }
            let body = serde_json::to_vec(&next).map_err(|e| e.to_string())?;
            let res = match &etag {
                Some(e) => {
                    let meta = Default::default();
                    let opts = CallOpts {
                        timeout: Some(std::time::Duration::from_secs(10)),
                        ..CallOpts::default()
                    };
                    self.io
                        .store
                        .put_if_match(
                            &self.io.paths.meta_bucket,
                            &self.io.paths.manifest(),
                            &body,
                            &meta,
                            e,
                            &opts,
                        )
                        .await
                        .map_err(|e| e.to_string())
                }
                None => {
                    store_manifest(
                        &self.io.store,
                        &self.io.paths.meta_bucket,
                        &self.io.paths.bucket,
                        &self.io.paths.ns,
                        &next,
                        None,
                    )
                    .await
                }
            };
            match res {
                Ok(CondPut::Written { etag: new_etag }) => {
                    self.manifest = next;
                    self.etag = Some(new_etag);
                    self.io
                        .write_manifest_copy(self.manifest.generation, &body)
                        .await?;
                    prune_manifest_copies(
                        &self.io.store,
                        &self.io.paths.meta_bucket,
                        &self.io,
                        self.manifest.generation,
                    )
                    .await;
                    return Ok(());
                }
                Ok(CondPut::Conflict) | Ok(CondPut::Missing) => {
                    let cur = load_manifest(
                        &self.io.store,
                        &self.io.paths.meta_bucket,
                        &self.io.paths.bucket,
                        &self.io.paths.ns,
                    )
                    .await?;
                    match cur {
                        Some((cur, cur_etag)) => {
                            if cur.writer_epoch > pending.writer_epoch {
                                return Err("fenced by higher writer_epoch".into());
                            }
                            // Only adopt if the remote manifest is byte-for-byte
                            // our intended generation (earlier timed-out write).
                            if cur == next {
                                self.manifest = cur;
                                self.etag = Some(cur_etag);
                                return Ok(());
                            }
                            pending = merge_manifest_rebase(&pending, &cur);
                            base_gen = cur.generation;
                            prev_list = cur.prev.clone();
                            etag = Some(cur_etag);
                        }
                        None => {
                            etag = None;
                            base_gen = pending.generation;
                            prev_list = pending.prev.clone();
                        }
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Err("MANIFEST commit conflict".into())
    }
}

fn merge_manifest_rebase(pending: &Manifest, cur: &Manifest) -> Manifest {
    let mut out = pending.clone();
    out.writer_epoch = pending.writer_epoch.max(cur.writer_epoch);
    out.timeline = pending.timeline.max(cur.timeline);
    out.fork_seq = pending.fork_seq.max(cur.fork_seq);
    out.descriptor_seq = pending.descriptor_seq.max(cur.descriptor_seq);
    if pending.descriptor.is_null() {
        out.descriptor = cur.descriptor.clone();
    }
    if pending.row_bytes == 0 {
        out.row_bytes = cur.row_bytes;
    }
    if pending.wal_floor == 0 {
        out.wal_floor = cur.wal_floor;
    }
    out.shards = vec![ShardRec::default(); SHARDS];
    for i in 0..SHARDS {
        let a = pending.shards.get(i).cloned().unwrap_or_default();
        let b = cur.shards.get(i).cloned().unwrap_or_default();
        let newer = match (a.e, a.s, a.n).cmp(&(b.e, b.s, b.n)) {
            std::cmp::Ordering::Greater => a,
            std::cmp::Ordering::Less => b,
            std::cmp::Ordering::Equal => {
                if a != b {
                    a
                } else {
                    b
                }
            }
        };
        out.shards[i] = newer;
    }
    let mut prev: Vec<u64> = cur
        .prev
        .iter()
        .chain(pending.prev.iter())
        .chain(std::iter::once(&cur.generation))
        .copied()
        .filter(|g| *g != cur.generation)
        .collect();
    prev.sort_unstable();
    prev.dedup();
    if prev.len() > 4 {
        let drop_n = prev.len() - 4;
        prev.drain(0..drop_n);
    }
    out.prev = prev;
    let mut hist = pending.history.clone();
    for h in &cur.history {
        if let Some(existing) = hist.iter_mut().find(|x| x.t == h.t) {
            if h.f < existing.f {
                existing.f = h.f;
            }
        } else {
            hist.push(h.clone());
        }
    }
    hist.sort_by_key(|h| h.t);
    if hist.len() > HISTORY_MAX {
        let drop_n = hist.len() - HISTORY_MAX;
        hist.drain(0..drop_n);
    }
    out.history = hist;
    out
}

const REC_EXT_MAGIC: &[u8; 8] = b"KVS3EXT1";

fn encode_rec_ext(recs: &[ObjRec]) -> Vec<u8> {
    let mut entries: Vec<(u32, &ObjRec)> = recs
        .iter()
        .enumerate()
        .filter(|(_, r)| {
            !r.ext_seg.is_empty()
                || r.ext_seg_off != 0
                || r.seg_row != r.ext_seg_off.min(u16::MAX as u32) as u16
                || !r.ext_mac.is_empty()
        })
        .map(|(i, r)| (i as u32, r))
        .collect();
    if entries.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    out.extend_from_slice(REC_EXT_MAGIC);
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    entries.sort_by_key(|(i, _)| *i);
    for (idx, r) in entries {
        out.extend_from_slice(&idx.to_le_bytes());
        let seg = r.ext_seg.as_bytes();
        out.extend_from_slice(&(seg.len().min(u16::MAX as usize) as u16).to_le_bytes());
        out.extend_from_slice(&seg[..seg.len().min(u16::MAX as usize)]);
        out.extend_from_slice(&r.ext_seg_off.to_le_bytes());
        let mac = r.ext_mac.as_bytes();
        out.extend_from_slice(&(mac.len().min(u16::MAX as usize) as u16).to_le_bytes());
        out.extend_from_slice(&mac[..mac.len().min(u16::MAX as usize)]);
    }
    out
}

fn apply_rec_ext(recs: &mut [ObjRec], ext: &[u8]) -> Result<(), V2LoadError> {
    if ext.is_empty() || !ext.starts_with(REC_EXT_MAGIC) {
        // Legacy/foreign ext blobs are ignored (forward compatible).
        return Ok(());
    }
    let mut off = REC_EXT_MAGIC.len();
    let need = |off: usize, n: usize| -> Result<(), V2LoadError> {
        if off + n > ext.len() {
            Err(V2LoadError::Corrupt("checkpoint ext truncated".into()))
        } else {
            Ok(())
        }
    };
    need(off, 4)?;
    let count = u32::from_le_bytes(ext[off..off + 4].try_into().unwrap()) as usize;
    off += 4;
    for _ in 0..count {
        need(off, 4)?;
        let idx = u32::from_le_bytes(ext[off..off + 4].try_into().unwrap()) as usize;
        off += 4;
        need(off, 2)?;
        let sl = u16::from_le_bytes(ext[off..off + 2].try_into().unwrap()) as usize;
        off += 2;
        need(off, sl + 4 + 2)?;
        let seg = String::from_utf8(ext[off..off + sl].to_vec())
            .map_err(|_| V2LoadError::Corrupt("checkpoint ext seg utf8".into()))?;
        off += sl;
        let seg_off = u32::from_le_bytes(ext[off..off + 4].try_into().unwrap());
        off += 4;
        let ml = u16::from_le_bytes(ext[off..off + 2].try_into().unwrap()) as usize;
        off += 2;
        need(off, ml)?;
        let mac = String::from_utf8(ext[off..off + ml].to_vec())
            .map_err(|_| V2LoadError::Corrupt("checkpoint ext mac utf8".into()))?;
        off += ml;
        if let Some(r) = recs.get_mut(idx) {
            r.ext_seg = seg;
            r.ext_seg_off = seg_off;
            r.ext_mac = mac;
            r.seg_row = seg_off.min(u16::MAX as u32) as u16;
        }
    }
    Ok(())
}

fn objrec_hash(r: &ObjRec) -> u64 {
    let mut b = Vec::with_capacity(36 + 36 + 24);
    b.extend_from_slice(&r.key);
    b.extend_from_slice(&r.parent);
    b.extend_from_slice(&r.pos.to_le_bytes());
    b.extend_from_slice(&r.len.to_le_bytes());
    b.extend_from_slice(&r.xxh3.to_le_bytes());
    b.extend_from_slice(&(r.t_store_ms / 1000).to_le_bytes());
    b.push(r.state.min(STATE_TOMB));
    b.push(r.class);
    b.push(r.durability);
    kvs3_common::xxh3::xxh3_u64(&b)
}

async fn list_max_wal_id(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    prefix: &str,
) -> Result<Option<u64>, String> {
    let mut token: Option<String> = None;
    let mut max = None;
    loop {
        let res = store
            .list(meta_bucket, Some(prefix), Some(1000), token.as_deref())
            .await
            .map_err(|e| format!("WAL LIST {prefix}: {e}"))?;
        if res.status != 200 {
            return Err(format!("WAL LIST {prefix} status {}", res.status));
        }
        for e in res.keys {
            if let Some(stem) = e
                .key
                .strip_prefix(prefix)
                .and_then(|s| s.strip_suffix(".kw"))
            {
                if let Ok(id) = u64::from_str_radix(stem, 16) {
                    max = Some(max.map(|m: u64| m.max(id)).unwrap_or(id));
                }
            }
        }
        match res.next_token {
            Some(t) => token = Some(t),
            None => break,
        }
    }
    Ok(max)
}

async fn load_latest_manifest_copy(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    io: &NsIo,
) -> Result<Option<(Manifest, String)>, String> {
    let prefix = format!("{}manifest/", io.paths.v2_prefix());
    let mut token: Option<String> = None;
    let mut gens: Vec<u64> = Vec::new();
    loop {
        let res = store
            .list(meta_bucket, Some(&prefix), Some(1000), token.as_deref())
            .await
            .map_err(|e| e.to_string())?;
        if res.status != 200 {
            return Ok(None);
        }
        for e in &res.keys {
            if let Some(g) = e
                .key
                .strip_prefix(&prefix)
                .and_then(|s| s.strip_suffix(".json"))
                .and_then(|s| u64::from_str_radix(s, 16).ok())
            {
                gens.push(g);
            }
        }
        match res.next_token {
            Some(t) => token = Some(t),
            None => break,
        }
    }
    gens.sort_unstable();
    gens.dedup();
    for g in gens.into_iter().rev() {
        let key = io.paths.manifest_copy(g);
        if let Some(body) = io.get_bytes(&key).await.ok().flatten() {
            if let Ok(m) = serde_json::from_slice::<Manifest>(&body) {
                // Ignore stale/misattributed copies whose embedded generation
                // or identity does not match the copy key/bucket.
                if m.generation == g
                    && m.bucket == io.paths.bucket
                    && m.ns == io.paths.ns
                    && m.validate().is_ok()
                {
                    let r = store
                        .get(meta_bucket, &key)
                        .await
                        .ok()
                        .and_then(|g| g.header("etag").map(|s| s.to_string()))
                        .unwrap_or_default();
                    return Ok(Some((m, r)));
                }
            }
        }
    }
    Ok(None)
}

/// Retain the newest 4 MANIFEST copies (CP-10 §4) using the sanitized meta
/// delete path; best-effort cleanup after a successful commit.
async fn prune_manifest_copies(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    io: &NsIo,
    current_gen: u64,
) {
    let prefix = format!("{}manifest/", io.paths.v2_prefix());
    let mut token: Option<String> = None;
    let mut entries: Vec<(u64, String)> = Vec::new();
    loop {
        let res = match store
            .list(meta_bucket, Some(&prefix), Some(1000), token.as_deref())
            .await
        {
            Ok(r) if r.status == 200 => r,
            _ => return,
        };
        for e in &res.keys {
            if let Some(g) = e
                .key
                .strip_prefix(&prefix)
                .and_then(|s| s.strip_suffix(".json"))
                .and_then(|s| u64::from_str_radix(s, 16).ok())
            {
                entries.push((g, e.key.clone()));
            }
        }
        match res.next_token {
            Some(t) => token = Some(t),
            None => break,
        }
    }
    entries.sort_by_key(|(g, _)| *g);
    // Keep the current generation plus the newest 4 previous generations
    // (MANIFEST prev length <= 4). Stale higher-generation copies are pruned.
    if entries.len() <= 5 {
        return;
    }
    let mut keep: Vec<(u64, String)> = Vec::new();
    if let Some(cur) = entries.iter().find(|(g, _)| *g == current_gen) {
        keep.push(cur.clone());
    }
    for e in entries.iter().rev() {
        if keep.len() >= 5 {
            break;
        }
        if !keep.iter().any(|(g, _)| *g == e.0) {
            keep.push(e.clone());
        }
    }
    let mut keys = Vec::new();
    for (g, key) in entries {
        if keep.iter().any(|(kg, _)| *kg == g) {
            continue;
        }
        if let Ok(dk) = kvs3_common::key::deletable_meta_key(&io.paths.bucket, &io.paths.ns, &key) {
            keys.push(dk);
        }
    }
    if !keys.is_empty() {
        let _ = crate::deleter::delete_cli_meta(
            store.as_ref(),
            std::time::Duration::from_secs(10),
            meta_bucket,
            &keys,
        )
        .await;
    }
}

/// Result of recovering a namespace from v2 MANIFEST/shards/WAL.
#[derive(Debug)]
pub struct LoadedV2 {
    pub manifest: Manifest,
    pub etag: String,
    pub records: BTreeMap<[u8; 36], ObjRec>,
    pub last_seq: u64,
    pub next_wal: u64,
    pub prev_crc: u32,
    pub damaged_wal: bool,
}

/// Boot helper: load/validate MANIFEST with transient vs corrupt classification.
pub async fn boot_manifest(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    bucket: &str,
    ns: &str,
) -> Result<Option<Manifest>, V2LoadError> {
    load_manifest_typed(store, meta_bucket, bucket, ns)
        .await
        .map(|v| v.map(|(m, _)| m))
}

async fn load_manifest_typed(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    bucket: &str,
    ns: &str,
) -> Result<Option<(Manifest, String)>, V2LoadError> {
    let key = super::format::manifest_key(meta_bucket, bucket, ns);
    let resp = store
        .get(meta_bucket, &key)
        .await
        .map_err(|e| classify_store_error(&e))?;
    if resp.status == 404 {
        return Ok(None);
    }
    if resp.status != 200 {
        if matches!(resp.status, 403 | 408 | 429) || resp.status >= 500 {
            return Err(V2LoadError::Transient(format!(
                "MANIFEST status {}",
                resp.status
            )));
        }
        return Err(V2LoadError::Corrupt(format!(
            "MANIFEST status {}",
            resp.status
        )));
    }
    let m: Manifest = serde_json::from_slice(&resp.body)
        .map_err(|e| V2LoadError::Corrupt(format!("MANIFEST json: {e}")))?;
    m.validate().map_err(V2LoadError::Corrupt)?;
    if m.bucket != bucket || m.ns != ns {
        return Err(V2LoadError::Corrupt(format!(
            "MANIFEST identity mismatch: {}/{} != {}/{}",
            m.bucket, m.ns, bucket, ns
        )));
    }
    let etag = resp.header("etag").unwrap_or("").to_string();
    Ok(Some((m, etag)))
}

async fn fetch_opt(io: &NsIo, key: &str) -> Result<Option<Vec<u8>>, V2LoadError> {
    match io.get_bytes(key).await {
        Ok(v) => Ok(v),
        Err(e) => Err(classify_store_error(&e)),
    }
}

async fn load_shard_records(
    io: &NsIo,
    manifest: &Manifest,
    shard: usize,
) -> Result<Vec<ObjRec>, V2LoadError> {
    let ent = manifest.shards.get(shard).cloned().unwrap_or_default();
    if ent.n == 0 {
        return Ok(Vec::new());
    }
    let key = io.paths.ckpt(shard as u8, ent.e, ent.s);
    let reason: String;
    match fetch_opt(io, &key).await? {
        Some(body) => match codec::decode_checkpoint(&body) {
            Ok((hdr, mut recs, ext, _crc)) => {
                if hdr.shard == shard as u8 {
                    apply_rec_ext(&mut recs, &ext)?;
                    return Ok(recs);
                }
                reason = format!("checkpoint shard mismatch {}/{}", hdr.shard, shard);
            }
            Err(e) => reason = format!("decode: {e}"),
        },
        None => reason = "missing".into(),
    }
    for prev_gen in manifest.prev.iter().rev() {
        let pkey = io.paths.manifest_copy(*prev_gen);
        let pbody = match fetch_opt(io, &pkey).await? {
            Some(b) => b,
            None => continue,
        };
        let pm: Manifest = match serde_json::from_slice(&pbody) {
            Ok(m) => m,
            Err(_) => continue,
        };
        let pe = pm.shards.get(shard).cloned().unwrap_or_default();
        if pe.n == 0 {
            continue;
        }
        let ck = io.paths.ckpt(shard as u8, pe.e, pe.s);
        let cb = match fetch_opt(io, &ck).await? {
            Some(b) => b,
            None => continue,
        };
        if let Ok((h, mut recs, ext, _)) = codec::decode_checkpoint(&cb) {
            if h.shard == shard as u8 {
                apply_rec_ext(&mut recs, &ext)?;
                return Ok(recs);
            }
        }
    }
    Err(V2LoadError::Corrupt(format!(
        "shard {shard} {reason} and no retained previous generation recovered it"
    )))
}

pub async fn recover_v2(
    store: Arc<dyn ObjectStore>,
    meta_bucket: &str,
    bucket: &str,
    ns: &str,
    now_ms: u64,
) -> Result<LoadedV2, String> {
    recover_v2_typed(store, meta_bucket, bucket, ns, now_ms)
        .await
        .map_err(|e| e.to_string())
}

pub async fn recover_v2_typed(
    store: Arc<dyn ObjectStore>,
    meta_bucket: &str,
    bucket: &str,
    ns: &str,
    now_ms: u64,
) -> Result<LoadedV2, V2LoadError> {
    let mut io = NsIo::new(store.clone(), meta_bucket, bucket, ns, 0, now_ms);
    let (mut manifest, etag) = match load_manifest_typed(&store, meta_bucket, bucket, ns).await? {
        Some(v) => v,
        None => match load_latest_manifest_copy(&store, meta_bucket, &io)
            .await
            .map_err(V2LoadError::Transient)?
        {
            Some(v) => v,
            None => return Err(V2LoadError::NoManifest),
        },
    };
    let mut records: BTreeMap<[u8; 36], ObjRec> = BTreeMap::new();
    for shard in 0..SHARDS {
        let recs = load_shard_records(&io, &manifest, shard).await?;
        for r in recs {
            records.insert(r.key, r);
        }
    }
    let (segs, end) = io.read_wal(manifest.wal_floor, 100_000).await;
    if let WalEnd::Transient { reason, .. } = &end {
        return Err(V2LoadError::Transient(format!("WAL read: {reason}")));
    }
    let mut last_seq = manifest.fork_seq;
    let mut damaged = false;
    for (hdr, recs, _crc) in &segs {
        for r in recs {
            apply_record(&mut records, &mut manifest, r, now_ms).map_err(V2LoadError::Corrupt)?;
            last_seq = last_seq.max(r.seq);
        }
        last_seq = last_seq.max(hdr.last_seq);
    }
    let (next_wal, prev_crc) = match end {
        WalEnd::Clean {
            next_id,
            prev_crc,
            last_seq: wl,
        } => {
            last_seq = last_seq.max(wl);
            (next_id, prev_crc)
        }
        WalEnd::Damaged {
            last_good,
            max_seen,
            ..
        } => {
            damaged = true;
            let next = max_seen
                .saturating_add(1)
                .max(last_good.saturating_add(1))
                .max(1);
            let crc = segs.last().map(|(_, _, crc)| *crc).unwrap_or(0);
            (next, crc)
        }
        WalEnd::Transient { .. } => unreachable!(),
    };
    for r in records.values() {
        last_seq = last_seq.max(r.mod_seq);
    }
    let _ = &mut io;
    Ok(LoadedV2 {
        manifest,
        etag,
        records,
        last_seq,
        next_wal,
        prev_crc,
        damaged_wal: damaged,
    })
}

fn apply_record(
    records: &mut BTreeMap<[u8; 36], ObjRec>,
    manifest: &mut Manifest,
    rec: &WalRecord,
    now_ms: u64,
) -> Result<(), String> {
    match rec.kind {
        REC_PUT => {
            if let Ok(obj) = ObjRec::decode(&rec.payload) {
                if let Some(existing) = records.get(&obj.key) {
                    if rec.seq <= existing.mod_seq {
                        return Ok(());
                    }
                }
                let mut o = obj;
                if o.t_store_ms > now_ms {
                    o.t_store_ms = now_ms;
                }
                o.mod_seq = rec.seq;
                records.insert(o.key, o);
            }
        }
        REC_TOMB => {
            if rec.payload.len() >= 41 {
                let mut key = [0u8; 36];
                key.copy_from_slice(&rec.payload[..36]);
                let gen = u32::from_le_bytes(rec.payload[36..40].try_into().unwrap());
                let reason = rec.payload[40];
                if !records.contains_key(&key) && reason != super::format::TOMB_ORPHAN {
                    return Ok(());
                }
                let entry = records.entry(key).or_insert_with(|| ObjRec {
                    key,
                    ..Default::default()
                });
                if rec.seq > entry.mod_seq {
                    entry.state = STATE_TOMB;
                    entry.gen = gen;
                    entry.mod_seq = rec.seq;
                    entry.tomb_at_s = (rec.at_ms / 1000) as u32;
                    entry.flags &= !(0x7 << 4);
                    entry.flags |= (reason & 0x7) << 4;
                    if (rec.flags & 1) != 0 {
                        entry.flags |= FLAG_UNREVIVABLE;
                    }
                }
            }
        }
        REC_DEL_INTENT => parse_key_gen(
            rec,
            |key, gen, records| {
                if let Some(o) = records.get_mut(&key) {
                    if rec.seq > o.mod_seq {
                        o.state = STATE_DELETING;
                        o.gen = gen;
                        o.mod_seq = rec.seq;
                        o.flags |= FLAG_RECHECK;
                    }
                }
            },
            records,
        ),
        REC_PURGE => {
            if rec.payload.len() >= 10 {
                let n = u16::from_le_bytes(rec.payload[8..10].try_into().unwrap()) as usize;
                let mut off = 10usize;
                for _ in 0..n {
                    if off + 41 > rec.payload.len() {
                        break;
                    }
                    let mut key = [0u8; 36];
                    key.copy_from_slice(&rec.payload[off..off + 36]);
                    let gen =
                        u32::from_le_bytes(rec.payload[off + 36..off + 40].try_into().unwrap());
                    let status = rec.payload[off + 40];
                    off += 41;
                    match status {
                        0..=2 => {
                            let fresh = records
                                .get(&key)
                                .map(|o| rec.seq > o.mod_seq)
                                .unwrap_or(false);
                            if fresh {
                                records.remove(&key);
                            }
                        }
                        3 | 4 => {
                            if let Some(o) = records.get_mut(&key) {
                                if rec.seq > o.mod_seq {
                                    o.state = STATE_TOMB;
                                    o.gen = gen;
                                    o.mod_seq = rec.seq;
                                    if status == 4 {
                                        o.flags |= FLAG_UNREVIVABLE;
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        REC_PLACE => {
            if rec.payload.len() >= 42 {
                let mut key = [0u8; 36];
                key.copy_from_slice(&rec.payload[..36]);
                let seg_ref = u32::from_le_bytes(rec.payload[36..40].try_into().unwrap());
                let seg_row = u16::from_le_bytes(rec.payload[40..42].try_into().unwrap());
                if let Some(o) = records.get_mut(&key) {
                    if rec.seq > o.mod_seq {
                        o.seg_ref = seg_ref;
                        o.seg_row = seg_row;
                        o.flags |= FLAG_SEG_REF;
                        o.mod_seq = rec.seq;
                    }
                }
            }
        }
        REC_HEAT => {
            if rec.payload.len() >= 2 {
                let n = u16::from_le_bytes(rec.payload[0..2].try_into().unwrap()) as usize;
                let mut off = 2usize;
                for _ in 0..n {
                    if off + 40 > rec.payload.len() {
                        break;
                    }
                    let mut key = [0u8; 36];
                    key.copy_from_slice(&rec.payload[off..off + 36]);
                    let t = u32::from_le_bytes(rec.payload[off + 36..off + 40].try_into().unwrap());
                    off += 40;
                    if let Some(o) = records.get_mut(&key) {
                        if t > o.t_access_s {
                            o.t_access_s = t;
                        }
                    }
                }
            }
        }
        REC_DESCRIPTOR => {
            if rec.seq > manifest.descriptor_seq {
                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&rec.payload) {
                    manifest.descriptor = v;
                    manifest.descriptor_seq = rec.seq;
                }
            }
        }
        REC_RESET => {
            // RESET is a barrier: records already newer than the barrier are
            // retained, anything at or below it is cleared.
            records.retain(|_, r| r.mod_seq > rec.seq);
        }
        REC_SEG_NEW => {}
        REC_FENCE => {
            if rec.payload.len() < 16 {
                return Err("FENCE payload truncated".into());
            }
            let epoch = u64::from_le_bytes(rec.payload[0..8].try_into().unwrap());
            let fork = rec.seq;
            manifest.writer_epoch = manifest.writer_epoch.max(epoch);
            manifest.timeline = manifest.timeline.max(epoch);
            if let Some(h) = manifest.history.iter_mut().find(|h| h.t == epoch) {
                if fork < h.f {
                    h.f = fork;
                }
            } else {
                manifest
                    .history
                    .push(super::format::HistoryEntry { t: epoch, f: fork });
                if manifest.history.len() > HISTORY_MAX {
                    let d = manifest.history.len() - HISTORY_MAX;
                    manifest.history.drain(0..d);
                }
            }
        }
        _ => return Err(format!("unknown WAL record kind {}", rec.kind)),
    }
    Ok(())
}

fn parse_key_gen<F>(rec: &WalRecord, mut f: F, records: &mut BTreeMap<[u8; 36], ObjRec>)
where
    F: FnMut([u8; 36], u32, &mut BTreeMap<[u8; 36], ObjRec>),
{
    if rec.payload.len() < 10 {
        return;
    }
    let n = u16::from_le_bytes(rec.payload[8..10].try_into().unwrap()) as usize;
    let mut off = 10usize;
    for _ in 0..n {
        if off + 40 > rec.payload.len() {
            break;
        }
        let mut key = [0u8; 36];
        key.copy_from_slice(&rec.payload[off..off + 36]);
        let gen = u32::from_le_bytes(rec.payload[off + 36..off + 40].try_into().unwrap());
        off += 40;
        f(key, gen, records);
    }
}

/// Compare two recovered views and return the sorted list of diverged shards.
pub fn diff_shards(a: &BTreeMap<[u8; 36], ObjRec>, b: &BTreeMap<[u8; 36], ObjRec>) -> Vec<u8> {
    let mut flags = [false; SHARDS];
    for (k, ra) in a {
        match b.get(k) {
            Some(rb) if rb == ra => {}
            _ => flags[k[0] as usize] = true,
        }
    }
    for k in b.keys() {
        if !a.contains_key(k) {
            flags[k[0] as usize] = true;
        }
    }
    flags
        .iter()
        .enumerate()
        .filter_map(|(i, &bad)| if bad { Some(i as u8) } else { None })
        .collect()
}

pub fn key_id_string(id: &[u8; 36]) -> String {
    let hex_part = hex::encode(&id[..32]);
    let group = u32::from_be_bytes(id[32..36].try_into().unwrap());
    format!("{hex_part}-g{group}")
}

/// Update only the MANIFEST role (shadow/primary) with CAS; never rewrites
/// existing shards/checkpoints.
pub async fn set_manifest_role(
    store: Arc<dyn ObjectStore>,
    meta_bucket: &str,
    bucket: &str,
    ns: &str,
    role: &str,
    now_ms: u64,
) -> Result<(), String> {
    let mut rt = V2Runtime::open(store, meta_bucket, bucket, ns, 0, now_ms, 128).await?;
    if rt.manifest.role != role {
        rt.manifest.role = role.to_string();
        rt.commit_manifest(now_ms).await?;
    }
    Ok(())
}

/// AV-12 restore: load a retained MANIFEST generation (optionally clamped at
/// --until), replay WAL, rewrite shards under a new writer epoch/timeline and
/// commit the MANIFEST before returning the recovered view.
pub async fn rollback_ns(
    store: Arc<dyn ObjectStore>,
    meta_bucket: &str,
    bucket: &str,
    ns: &str,
    generation: u64,
    until_ms: Option<u64>,
    now_ms: u64,
) -> Result<LoadedV2, String> {
    let io_ro = NsIo::new(store.clone(), meta_bucket, bucket, ns, 0, now_ms);
    let mk = io_ro.paths.manifest_copy(generation);
    let mbody = io_ro
        .get_bytes(&mk)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("manifest generation {generation} not found"))?;
    let src: Manifest = serde_json::from_slice(&mbody).map_err(|e| e.to_string())?;
    src.validate()?;
    if let Some(u) = until_ms {
        if src.written_at_ms > u {
            return Err(format!(
                "manifest generation {generation} written_at_ms {} is later than --until {u}",
                src.written_at_ms
            ));
        }
    }
    let mut records: BTreeMap<[u8; 36], ObjRec> = BTreeMap::new();
    for shard in 0..SHARDS {
        let ent = src.shards.get(shard).cloned().unwrap_or_default();
        if ent.n == 0 {
            continue;
        }
        let key = io_ro.paths.ckpt(shard as u8, ent.e, ent.s);
        let body = io_ro
            .get_bytes(&key)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("rollback shard {shard} checkpoint missing"))?;
        let (hdr, mut recs, ext, _) = codec::decode_checkpoint(&body)?;
        if hdr.shard != shard as u8 {
            return Err(format!("checkpoint shard mismatch {}/{}", hdr.shard, shard));
        }
        apply_rec_ext(&mut recs, &ext).map_err(|e| e.to_string())?;
        for r in recs {
            records.insert(r.key, r);
        }
    }
    let (segs, _end) = io_ro.read_wal(src.wal_floor, 100_000).await;
    let mut manifest = src.clone();
    let mut last_seq = src.fork_seq;
    for (hdr, recs, _) in &segs {
        for r in recs {
            if let Some(u) = until_ms {
                if r.at_ms > u {
                    continue;
                }
            }
            apply_record(&mut records, &mut manifest, r, until_ms.unwrap_or(now_ms))?;
            last_seq = last_seq.max(r.seq);
        }
        if until_ms.is_none() {
            last_seq = last_seq.max(hdr.last_seq);
        }
    }
    for r in records.values() {
        last_seq = last_seq.max(r.mod_seq);
    }
    let current = load_manifest(&store, meta_bucket, bucket, ns).await?;
    let epoch = current
        .as_ref()
        .map(|(m, _)| m.writer_epoch)
        .unwrap_or(0)
        .max(manifest.writer_epoch)
        .max(manifest.timeline)
        .saturating_add(1)
        .max(1);
    let mut rt = V2Runtime::open(
        store.clone(),
        meta_bucket,
        bucket,
        ns,
        epoch,
        now_ms,
        src.row_bytes.max(128),
    )
    .await?;
    let wal_floor = rt.next_wal.max(1);
    rt.manifest.role = "primary".to_string();
    rt.manifest.life = "active".to_string();
    rt.manifest.frozen_at_ms = 0;
    rt.manifest.truncated = false;
    rt.manifest.writer_epoch = epoch;
    rt.manifest.timeline = epoch;
    rt.manifest.fork_seq = last_seq;
    rt.manifest.descriptor = src.descriptor.clone();
    rt.manifest.row_bytes = src.row_bytes;
    rt.manifest.history.push(super::format::HistoryEntry {
        t: epoch,
        f: last_seq,
    });
    if rt.manifest.history.len() > HISTORY_MAX {
        let d = rt.manifest.history.len() - HISTORY_MAX;
        rt.manifest.history.drain(0..d);
    }
    let mut shards: Vec<Vec<ObjRec>> = vec![Vec::new(); SHARDS];
    for r in records.values() {
        if r.state == STATE_GHOST {
            continue;
        }
        shards[r.key[0] as usize].push(r.clone());
    }
    rt.manifest.shards.resize(SHARDS, ShardRec::default());
    for (shard, list) in shards.iter().enumerate() {
        if list.is_empty() {
            rt.manifest.shards[shard] = ShardRec {
                e: epoch,
                s: last_seq,
                n: 0,
                l: 0,
                c: 0,
            };
            continue;
        }
        rt.checkpoint_shard(shard as u8, list, last_seq, now_ms)
            .await?;
    }
    rt.manifest.wal_floor = wal_floor;
    rt.commit_manifest(now_ms).await?;
    Ok(LoadedV2 {
        manifest: rt.manifest.clone(),
        etag: rt.etag.clone().unwrap_or_default(),
        records,
        last_seq,
        next_wal: wal_floor,
        prev_crc: 0,
        damaged_wal: false,
    })
}

/// Export a recovered v2 namespace as v1 JSON (CP-11 §10).
pub fn export_v1_json(loaded: &LoadedV2, now_ms: u64) -> Result<Vec<u8>, String> {
    let mut objs = serde_json::Map::new();
    for (k, r) in &loaded.records {
        if r.state == STATE_GHOST {
            continue;
        }
        let parent = if r.parent == [0u8; 36] {
            "-".to_string()
        } else {
            key_id_string(&r.parent)
        };
        let state = if r.state == STATE_PRESENT {
            serde_json::json!({"state": "present"})
        } else {
            serde_json::json!({"state": "tomb", "at_ms": (r.tomb_at_s as u64) * 1000})
        };
        let class = match r.class {
            1 => "session",
            2 => "shared",
            _ => "auto",
        };
        let durability = if r.durability == 1 { "temp" } else { "durable" };
        let seg = if r.ext_seg.is_empty() && r.seg_ref != 0 {
            format!("seg-ref-{}", r.seg_ref)
        } else {
            r.ext_seg.clone()
        };
        let seg_off = r.ext_seg_off;
        let tomb_reason = match (r.flags >> 4) & 0x7 {
            1 => "lru",
            2 => "ttl",
            3 => "absent",
            4 => "corrupt",
            5 => "orphan",
            _ => "admin",
        };
        let obj = serde_json::json!({
            "len": r.len,
            "pos": r.pos,
            "parent": parent,
            "class": class,
            "xxh3": format!("{:016x}", r.xxh3),
            "t_store": r.t_store_ms,
            "t_access": (r.t_access_s as u64) * 1000,
            "hits": 0,
            "state": state,
            "durability": durability,
            "seg": seg,
            "seg_off": seg_off,
            "mac": r.ext_mac,
            "gen": r.gen,
            "deleting": r.state == STATE_DELETING,
            "tomb_reason": if r.state == STATE_PRESENT { "" } else { tomb_reason },
        });
        objs.insert(key_id_string(k), obj);
    }
    let root = serde_json::json!({
        "objs": objs,
        "child_count": {},
        "claims": {},
        "frontier": {},
        "log": [],
        "descriptor": loaded.manifest.descriptor,
        "snapshot": null,
        "state_id": crate::state::fresh_state_id(),
        "seq": loaded.last_seq,
        "last_snapshot_adds": 0,
        "read_enabled": true,
        "write_enabled": true,
        "last_active_ms": now_ms,
    });
    serde_json::to_vec(&root).map_err(|e| e.to_string())
}

pub fn key_string_to_id(s: &str) -> Option<[u8; 36]> {
    let (hex_part, group_part) = s.rsplit_once("-g")?;
    if hex_part.len() != 64 {
        return None;
    }
    let bytes = hex::decode(hex_part).ok()?;
    if bytes.len() != 32 {
        return None;
    }
    let group: u32 = group_part.parse().ok()?;
    let mut out = [0u8; 36];
    out[..32].copy_from_slice(&bytes);
    out[32..].copy_from_slice(&group.to_be_bytes());
    Some(out)
}

pub fn obj_to_rec(key: &str, o: &Obj, mod_seq: u64) -> Option<ObjRec> {
    let kid = key_string_to_id(key)?;
    let parent = if o.parent.is_empty() || o.parent == "-" {
        [0u8; 36]
    } else {
        key_string_to_id(&o.parent).unwrap_or([0u8; 36])
    };
    let xxh3 = u64::from_str_radix(&o.xxh3, 16).unwrap_or(0);
    let state = match o.state {
        ObjState::Present => STATE_PRESENT,
        ObjState::Tomb { .. } if o.deleting => STATE_DELETING,
        ObjState::Tomb { .. } => STATE_TOMB,
    };
    let tomb_at_s = match o.state {
        ObjState::Tomb { at_ms } => (at_ms / 1000) as u32,
        _ => 0,
    };
    let class = match o.class {
        Class::Session => 1,
        Class::Shared => 2,
        _ => 0,
    };
    let durability = match o.durability {
        Durability::Temp => 1,
        Durability::Durable => 0,
    };
    let mut flags = 0u8;
    if !o.seg.is_empty() {
        flags |= FLAG_SEG_REF;
    }
    if !o.mac.is_empty() {
        flags |= crate::persist2::format::FLAG_MAC_EXT;
    }
    if o.deleting {
        flags |= FLAG_RECHECK;
    }
    if matches!(o.state, ObjState::Tomb { .. }) {
        let code = match o.tomb_reason.as_str() {
            "lru" => super::format::TOMB_LRU,
            "ttl" => super::format::TOMB_TTL,
            "absent" => super::format::TOMB_MISSING,
            "corrupt" => super::format::TOMB_CORRUPT,
            "orphan" => super::format::TOMB_ORPHAN,
            _ => super::format::TOMB_ADMIN,
        };
        flags &= !(0x7 << 4);
        flags |= (code & 0x7) << 4;
    }
    Some(ObjRec {
        key: kid,
        parent,
        pos: o.pos,
        len: o.len,
        xxh3,
        t_store_ms: o.t_store,
        t_access_s: (o.t_access / 1000) as u32,
        gen: o.gen,
        mod_seq,
        state,
        class,
        durability,
        flags,
        tomb_at_s,
        seg_ref: 0,
        seg_row: o.seg_off.min(u16::MAX as u32) as u16,
        ext_seg: o.seg.clone(),
        ext_seg_off: o.seg_off,
        ext_mac: o.mac.clone(),
    })
}

pub fn ns_state_to_recs(st: &NsState) -> Vec<ObjRec> {
    let mut out = Vec::with_capacity(st.objs.len());
    for (k, o) in &st.objs {
        if let Some(r) = obj_to_rec(k, o, st.seq) {
            out.push(r);
        }
    }
    // Deterministic ordering: checkpoint bytes must be stable across HashMap
    // iteration orders and restarts.
    out.sort_by_key(|a| a.key);
    out
}

pub fn rec_to_obj(r: &ObjRec) -> (String, Obj) {
    let key = key_id_string(&r.key);
    let parent = if r.parent == [0u8; 36] {
        "-".to_string()
    } else {
        key_id_string(&r.parent)
    };
    let deleting = r.state == STATE_DELETING;
    let state = if r.state == STATE_PRESENT {
        ObjState::Present
    } else {
        ObjState::Tomb {
            at_ms: (r.tomb_at_s as u64) * 1000,
        }
    };
    let class = match r.class {
        1 => Class::Session,
        2 => Class::Shared,
        _ => Class::Auto,
    };
    let durability = if r.durability == 1 {
        Durability::Temp
    } else {
        Durability::Durable
    };
    let obj = Obj {
        len: r.len,
        pos: r.pos,
        parent,
        class,
        xxh3: format!("{:016x}", r.xxh3),
        t_store: r.t_store_ms,
        t_access: (r.t_access_s as u64) * 1000,
        hits: 0,
        state,
        durability,
        seg: r.ext_seg.clone(),
        seg_off: if r.ext_seg_off != 0 {
            r.ext_seg_off
        } else {
            r.seg_row as u32
        },
        mac: r.ext_mac.clone(),
        gen: r.gen,
        deleting,
        tomb_reason: if r.state == STATE_PRESENT {
            String::new()
        } else {
            match (r.flags >> 4) & 0x7 {
                1 => "lru",
                2 => "ttl",
                3 => "absent",
                4 => "corrupt",
                5 => "orphan",
                _ => "admin",
            }
            .to_string()
        },
    };
    (key, obj)
}

pub fn loaded_to_ns_state(loaded: &LoadedV2, now_ms: u64) -> NsState {
    let mut st = NsState {
        seq: loaded.last_seq,
        log_floor: loaded.last_seq,
        last_active_ms: now_ms,
        manifest_role: Some(loaded.manifest.role.clone()),
        manifest_life: Some(loaded.manifest.life.clone()),
        truncated: if loaded.manifest.truncated {
            Some("manifest_truncated".to_string())
        } else {
            None
        },
        ..NsState::default()
    };
    for r in loaded.records.values() {
        if r.state == STATE_GHOST {
            continue;
        }
        let (k, o) = rec_to_obj(r);
        st.objs.insert(k, o);
    }
    if !loaded.manifest.descriptor.is_null() {
        if let Ok(d) = serde_json::from_value(loaded.manifest.descriptor.clone()) {
            st.descriptor = Some(d);
        }
    }
    st.rebuild_indexes();
    st
}

#[cfg(test)]
#[path = "../tests/persist2_runtime.rs"]
mod tests;
