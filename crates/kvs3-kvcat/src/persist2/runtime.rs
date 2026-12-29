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
        let mut io = NsIo::new(store.clone(), meta_bucket, bucket, ns, writer_epoch, now_ms);
        io.nonce = now_ms.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (std::process::id() as u64);
        let nonce = io.nonce;
        let wal_prefix = format!("{}wal/", io.paths.v2_prefix());
        let max_existing = list_max_wal_id(&store, meta_bucket, &wal_prefix).await;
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
                        ..Manifest::default()
                    };
                    m.history.push(super::format::HistoryEntry {
                        t: writer_epoch,
                        f: 0,
                    });
                    let body = serde_json::to_vec(&m).map_err(|e| e.to_string())?;
                    match store_manifest(&store, meta_bucket, bucket, ns, &m, None).await {
                        Ok(CondPut::Written { etag }) => (m, Some(etag)),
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
        let next_wal = max_existing
            .map(|m| m.saturating_add(1))
            .unwrap_or_else(|| {
                if manifest.wal_floor > 0 {
                    manifest.wal_floor
                } else {
                    1
                }
            });
        Ok(Self {
            io,
            manifest,
            etag,
            next_wal: next_wal.max(1),
            prev_crc: 0,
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
        let (body, crc) = codec::encode_checkpoint(&hdr, recs, &[])?;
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
        self.commit_manifest(now_ms).await?;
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

    /// Update MANIFEST with a conditional CAS. Every commit increments generation.
    #[allow(clippy::never_loop)]
    pub async fn commit_manifest(&mut self, now_ms: u64) -> Result<(), String> {
        self.manifest.role = self.manifest.role.clone();
        self.manifest.generation = self.manifest.generation.saturating_add(1);
        self.manifest.written_at_ms = now_ms;
        let mut next = self.manifest.clone();
        let body = serde_json::to_vec(&next).map_err(|e| e.to_string())?;
        for _ in 0..4 {
            let res = match &self.etag {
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
                Ok(CondPut::Written { etag }) => {
                    self.manifest = next;
                    self.etag = Some(etag);
                    self.io
                        .write_manifest_copy(self.manifest.generation, &body)
                        .await?;
                    return Ok(());
                }
                Ok(CondPut::Conflict) | Ok(CondPut::Missing) => {
                    // Read back: if the previous timed-out write landed this
                    // generation/epoch, adopt it; otherwise re-read baseline.
                    if let Some((cur, etag)) = load_manifest(
                        &self.io.store,
                        &self.io.paths.meta_bucket,
                        &self.io.paths.bucket,
                        &self.io.paths.ns,
                    )
                    .await?
                    {
                        if cur.generation == next.generation
                            && cur.writer_epoch == next.writer_epoch
                        {
                            self.manifest = cur;
                            self.etag = Some(etag);
                            return Ok(());
                        }
                        if cur.writer_epoch > next.writer_epoch {
                            return Err("fenced by higher writer_epoch".into());
                        }
                        self.manifest = cur;
                        self.etag = Some(etag);
                        next.generation = self.manifest.generation.saturating_add(1);
                        next.written_at_ms = now_ms;
                        let b = serde_json::to_vec(&next).map_err(|e| e.to_string())?;
                        let _ = b;
                    } else {
                        self.etag = None;
                    }
                }
                Err(e) => return Err(e),
            }
            // Rebuild body for retry after baseline refresh.
            next.generation = self.manifest.generation.saturating_add(1);
            let body2 = serde_json::to_vec(&next).map_err(|e| e.to_string())?;
            // Loop with updated body by re-encoding below via a short recursive
            // call is avoided by assigning through a helper.
            return self.commit_manifest_with(now_ms, &body2).await;
        }
        Err("MANIFEST commit conflict".into())
    }

    async fn commit_manifest_with(&mut self, now_ms: u64, _body: &[u8]) -> Result<(), String> {
        let _ = now_ms;
        // Retry via the public entry once; guarded by generation growth.
        let mut next = self.manifest.clone();
        next.generation = next.generation.saturating_add(1);
        next.written_at_ms = now_ms;
        let body = serde_json::to_vec(&next).map_err(|e| e.to_string())?;
        let res = match &self.etag {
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
            Ok(CondPut::Written { etag }) => {
                self.manifest = next;
                self.etag = Some(etag);
                self.io
                    .write_manifest_copy(self.manifest.generation, &body)
                    .await?;
                Ok(())
            }
            Ok(CondPut::Conflict) | Ok(CondPut::Missing) => Err("MANIFEST commit conflict".into()),
            Err(e) => Err(e),
        }
    }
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
) -> Option<u64> {
    let mut token: Option<String> = None;
    let mut max = None;
    loop {
        let res = store
            .list(meta_bucket, Some(prefix), Some(1000), token.as_deref())
            .await
            .ok()?;
        if res.status != 200 {
            return None;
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
    max
}

async fn load_latest_manifest_copy(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    io: &NsIo,
) -> Result<Option<(Manifest, String)>, String> {
    let prefix = format!("{}/manifest/", io.paths.v2_prefix());
    let res = store
        .list(meta_bucket, Some(&prefix), Some(1000), None)
        .await
        .map_err(|e| e.to_string())?;
    if res.status != 200 {
        return Ok(None);
    }
    let mut gens: Vec<u64> = res
        .keys
        .iter()
        .filter_map(|e| {
            e.key
                .strip_prefix(&prefix)
                .and_then(|s| s.strip_suffix(".json"))
                .and_then(|s| u64::from_str_radix(s, 16).ok())
        })
        .collect();
    gens.sort_unstable();
    for g in gens.into_iter().rev() {
        let key = io.paths.manifest_copy(g);
        if let Some(body) = io.get_bytes(&key).await.ok().flatten() {
            if let Ok(m) = serde_json::from_slice::<Manifest>(&body) {
                if m.validate().is_ok() {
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

/// Result of recovering a namespace from v2 MANIFEST/shards/WAL.
pub struct LoadedV2 {
    pub manifest: Manifest,
    pub etag: String,
    pub records: BTreeMap<[u8; 36], ObjRec>,
    pub last_seq: u64,
    pub next_wal: u64,
    pub prev_crc: u32,
    pub damaged_wal: bool,
}

pub async fn recover_v2(
    store: Arc<dyn ObjectStore>,
    meta_bucket: &str,
    bucket: &str,
    ns: &str,
    now_ms: u64,
) -> Result<LoadedV2, String> {
    let mut io = NsIo::new(store.clone(), meta_bucket, bucket, ns, 0, now_ms);
    let (mut manifest, etag) = match load_manifest(&store, meta_bucket, bucket, ns).await? {
        Some(v) => v,
        None => load_latest_manifest_copy(&store, meta_bucket, &io)
            .await?
            .ok_or("no v2 MANIFEST")?,
    };
    let mut records: BTreeMap<[u8; 36], ObjRec> = BTreeMap::new();
    for (shard, ent) in manifest.shards.iter().enumerate() {
        if ent.n == 0 {
            continue;
        }
        let key = io.paths.ckpt(shard as u8, ent.e, ent.s);
        if let Some(body) = io.get_bytes(&key).await.map_err(|e| e.to_string())? {
            let (hdr, recs, _ext, _crc) = codec::decode_checkpoint(&body)?;
            if hdr.shard != shard as u8 {
                return Err(format!("checkpoint shard mismatch {}/{}", hdr.shard, shard));
            }
            for r in recs {
                records.insert(r.key, r);
            }
        } else {
            // Missing shard: fall back to previous manifest generation if any.
            let mut recovered = false;
            for prev_gen in manifest.prev.iter().rev() {
                let pkey = io.paths.manifest_copy(*prev_gen);
                if let Some(pbody) = io.get_bytes(&pkey).await.ok().flatten() {
                    if let Ok(pm) = serde_json::from_slice::<Manifest>(&pbody) {
                        if let Some(pe) = pm.shards.get(shard) {
                            let ck = io.paths.ckpt(shard as u8, pe.e, pe.s);
                            if let Some(cb) = io.get_bytes(&ck).await.ok().flatten() {
                                if let Ok((_, recs, _, _)) = codec::decode_checkpoint(&cb) {
                                    for r in recs {
                                        records.insert(r.key, r);
                                    }
                                    recovered = true;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            let _ = recovered;
        }
    }
    let (segs, end) = io.read_wal(manifest.wal_floor, 100_000).await;
    let mut last_seq = manifest.fork_seq;
    let mut damaged = false;
    for (hdr, recs, _crc) in &segs {
        for r in recs {
            apply_record(&mut records, &mut manifest, r, now_ms);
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
        WalEnd::Damaged { last_good, .. } => {
            damaged = true;
            (last_good.saturating_add(1).max(1), 0)
        }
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
) {
    match rec.kind {
        REC_PUT => {
            if let Ok(obj) = ObjRec::decode(&rec.payload) {
                if rec.seq <= obj.mod_seq {
                    return;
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
                            records.remove(&key);
                        }
                        3 | 4 => {
                            if let Some(o) = records.get_mut(&key) {
                                o.state = STATE_TOMB;
                                o.gen = gen;
                                o.mod_seq = rec.seq;
                                if status == 4 {
                                    o.flags |= FLAG_UNREVIVABLE;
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
            if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&rec.payload) {
                manifest.descriptor = v;
            }
        }
        REC_RESET => {
            records.clear();
        }
        REC_SEG_NEW => {}
        REC_FENCE if rec.payload.len() >= 16 => {
            let epoch = u64::from_le_bytes(rec.payload[0..8].try_into().unwrap());
            let fork = rec.seq;
            if !manifest.history.iter().any(|h| h.t == epoch) {
                manifest
                    .history
                    .push(super::format::HistoryEntry { t: epoch, f: fork });
                if manifest.history.len() > HISTORY_MAX {
                    let d = manifest.history.len() - HISTORY_MAX;
                    manifest.history.drain(0..d);
                }
            }
        }
        _ => {}
    }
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
            "seg": "",
            "seg_off": 0,
            "mac": "",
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
        "state_id": 1u64,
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
    Some(ObjRec {
        key: kid,
        parent,
        pos: o.pos,
        len: o.len,
        xxh3,
        t_store_ms: o.t_store,
        t_access_s: (o.t_access / 1000) as u32,
        gen: 0,
        mod_seq,
        state,
        class,
        durability,
        flags,
        tomb_at_s,
        seg_ref: 0,
        seg_row: o.seg_off.min(u16::MAX as u32) as u16,
    })
}

pub fn ns_state_to_recs(st: &NsState) -> Vec<ObjRec> {
    let mut out = Vec::with_capacity(st.objs.len());
    for (k, o) in &st.objs {
        if let Some(r) = obj_to_rec(k, o, st.seq) {
            out.push(r);
        }
    }
    out
}

pub fn rec_to_obj(r: &ObjRec) -> (String, Obj) {
    let key = key_id_string(&r.key);
    let parent = if r.parent == [0u8; 36] {
        "-".to_string()
    } else {
        key_id_string(&r.parent)
    };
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
        seg: String::new(),
        seg_off: r.seg_row as u32,
        mac: String::new(),
    };
    (key, obj)
}

pub fn loaded_to_ns_state(loaded: &LoadedV2, now_ms: u64) -> NsState {
    let mut st = NsState {
        seq: loaded.last_seq,
        log_floor: loaded.last_seq,
        last_active_ms: now_ms,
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
