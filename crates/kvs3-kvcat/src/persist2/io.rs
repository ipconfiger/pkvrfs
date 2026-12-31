//! Per-namespace v2 metadata I/O (CP-10 §2, AV-04 hooks).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use kvs3_common::s3::{CallOpts, CondPut, ObjectStore, StoreError};

use super::format::{checkpoint_key, manifest_copy_key, manifest_key, snap_latest_key, wal2_key};
use super::wal::{WalHeader, WalRecord};

#[derive(Debug, Clone)]
pub struct NsPaths {
    pub meta_bucket: String,
    pub bucket: String,
    pub ns: String,
}

impl NsPaths {
    pub fn new(meta_bucket: &str, bucket: &str, ns: &str) -> Self {
        Self {
            meta_bucket: meta_bucket.to_string(),
            bucket: bucket.to_string(),
            ns: ns.to_string(),
        }
    }
    pub fn wal(&self, wal_id: u64) -> String {
        wal2_key(&self.meta_bucket, &self.bucket, &self.ns, wal_id)
    }
    pub fn ckpt(&self, shard: u8, writer_epoch: u64, base_seq: u64) -> String {
        checkpoint_key(
            &self.meta_bucket,
            &self.bucket,
            &self.ns,
            shard,
            writer_epoch,
            base_seq,
        )
    }
    pub fn manifest(&self) -> String {
        manifest_key(&self.meta_bucket, &self.bucket, &self.ns)
    }
    pub fn manifest_copy(&self, generation: u64) -> String {
        manifest_copy_key(&self.meta_bucket, &self.bucket, &self.ns, generation)
    }
    pub fn snap_latest(&self) -> String {
        snap_latest_key(&self.meta_bucket, &self.bucket, &self.ns)
    }
    pub fn v2_prefix(&self) -> String {
        format!("kvcat-meta/{}/{}/v2/", self.bucket, self.ns)
    }
}

/// A frozen WAL segment: once constructed, retries always send identical bytes.
#[derive(Debug, Clone)]
pub struct FrozenSeg {
    pub wal_id: u64,
    pub key: String,
    pub bytes: Bytes,
    pub nonce: u64,
    pub crc: u32,
    pub first_seq: u64,
    pub last_seq: u64,
    pub writer_epoch: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Append {
    Durable,
    Occupied(WalHeader),
    Unconfirmed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WalEnd {
    Clean {
        next_id: u64,
        prev_crc: u32,
        last_seq: u64,
    },
    Damaged {
        last_good: u64,
        max_seen: u64,
        reason: String,
    },
    /// A transient GET failure (timeout/5xx/connection/403). Must not be
    /// treated as a truncated/damaged WAL; caller retries or stays Loading.
    Transient { last_good: u64, reason: String },
}

pub fn is_transient_store_error(e: &StoreError) -> bool {
    match e {
        StoreError::Timeout(_) | StoreError::Http(_) | StoreError::Uncertain(_) => true,
        StoreError::Status { status, .. } => {
            *status == 403 || *status == 408 || *status == 429 || *status >= 500
        }
        _ => false,
    }
}

#[derive(Clone)]
pub struct NsIo {
    pub store: Arc<dyn ObjectStore>,
    pub paths: NsPaths,
    pub writer_epoch: u64,
    pub nonce: u64,
}

impl NsIo {
    pub fn new(
        store: Arc<dyn ObjectStore>,
        meta_bucket: &str,
        bucket: &str,
        ns: &str,
        writer_epoch: u64,
        nonce: u64,
    ) -> Self {
        Self {
            store,
            paths: NsPaths::new(meta_bucket, bucket, ns),
            writer_epoch,
            nonce,
        }
    }

    fn opts(&self, timeout_ms: u64) -> CallOpts {
        CallOpts {
            timeout: Some(Duration::from_millis(timeout_ms)),
            ..CallOpts::default()
        }
    }

    pub async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let r = self
            .store
            .get_opts(&self.paths.meta_bucket, key, &self.opts(10_000))
            .await?;
        if r.status == 404 {
            return Ok(None);
        }
        if r.status != 200 {
            return Err(StoreError::Status {
                status: r.status,
                code: String::from_utf8_lossy(&r.body).to_string(),
            });
        }
        Ok(Some(r.body))
    }

    /// Put a new object (`If-None-Match: *`) with the same frozen bytes on
    /// every retry. Conflict reads back to decide whether our earlier timed-out
    /// write took effect.
    pub async fn append(&self, seg: &FrozenSeg) -> Append {
        let meta = BTreeMap::new();
        let opts = self.opts(10_000);
        let mut delay_ms = 100u64;
        loop {
            match self
                .store
                .put_if_absent(
                    &self.paths.meta_bucket,
                    &seg.key,
                    seg.bytes.as_ref(),
                    &meta,
                    &opts,
                )
                .await
            {
                Ok(CondPut::Written { .. }) => return Append::Durable,
                Ok(CondPut::Conflict) | Ok(CondPut::Missing) => {
                    match self.get_bytes(&seg.key).await {
                        Ok(Some(body)) => match super::codec::decode_wal_body(&body) {
                            Ok((h, _, crc))
                                if h.nonce == seg.nonce
                                    && crc == seg.crc
                                    && h.wal_id == seg.wal_id =>
                            {
                                return Append::Durable;
                            }
                            Ok((h, _, _)) => return Append::Occupied(h),
                            Err(_) => {
                                return Append::Occupied(
                                    WalHeader::decode(&[0u8; 64]).unwrap_or_default(),
                                )
                            }
                        },
                        Ok(None) => {}
                        Err(_) => {}
                    }
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    delay_ms = (delay_ms * 2).min(2000);
                }
                Err(StoreError::Unsupported(_)) => {
                    // Degraded test stores without conditional writes.
                    let r = match self
                        .store
                        .put_opts(
                            &self.paths.meta_bucket,
                            &seg.key,
                            seg.bytes.as_ref(),
                            &meta,
                            &opts,
                        )
                        .await
                    {
                        Ok(r) => r,
                        Err(StoreError::NotWriter) | Err(StoreError::Uncertain(_)) => {
                            return Append::Unconfirmed;
                        }
                        Err(_) => {
                            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                            delay_ms = (delay_ms * 2).min(2000);
                            continue;
                        }
                    };
                    if r.status == 200 {
                        return Append::Durable;
                    }
                }
                Err(StoreError::NotWriter) | Err(StoreError::Uncertain(_)) => {
                    // Lease lost or outcome uncertain: never blind-retry a
                    // possibly executed write; report Unconfirmed.
                    return Append::Unconfirmed;
                }
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    delay_ms = (delay_ms * 2).min(2000);
                }
            }
        }
    }

    pub async fn append_bytes_written(&self, seg: &FrozenSeg) -> Result<(), String> {
        // Convenience for callers that want first result only.
        match self.append(seg).await {
            Append::Durable => Ok(()),
            Append::Occupied(_) => Err("occupied".into()),
            Append::Unconfirmed => Err("unconfirmed".into()),
        }
    }

    pub async fn put_new(&self, key: &str, body: &[u8]) -> Result<CondPut, String> {
        let meta = BTreeMap::new();
        self.store
            .put_if_absent(
                &self.paths.meta_bucket,
                key,
                body,
                &meta,
                &self.opts(10_000),
            )
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn write_manifest_copy(&self, generation: u64, body: &[u8]) -> Result<(), String> {
        let key = self.paths.manifest_copy(generation);
        for _ in 0..2 {
            match self.put_new(&key, body).await {
                Ok(CondPut::Written { .. }) => return Ok(()),
                Ok(_) => return Ok(()),
                Err(_) => {}
            }
        }
        Ok(())
    }

    /// Read WAL segments from `floor` sequentially, validating wal_id and the
    /// prev_crc chain. A 404 stops cleanly (with one look-ahead for gaps).
    pub async fn read_wal(
        &self,
        floor: u64,
        max_segments: usize,
    ) -> (Vec<(WalHeader, Vec<WalRecord>, u32)>, WalEnd) {
        let mut out = Vec::new();
        let mut id = floor.max(1);
        let mut prev_crc = 0u32;
        let mut last_seq = 0u64;
        while out.len() < max_segments {
            let key = self.paths.wal(id);
            let fetched = {
                let mut attempt = 0u32;
                loop {
                    match self.get_bytes(&key).await {
                        Err(e) if is_transient_store_error(&e) && attempt < 2 => {
                            attempt += 1;
                            tokio::time::sleep(Duration::from_millis(10 * attempt as u64)).await;
                        }
                        other => break other,
                    }
                }
            };
            match fetched {
                Ok(Some(body)) => match super::codec::decode_wal_body(&body) {
                    Ok((h, recs, crc)) => {
                        if h.wal_id != id {
                            return (
                                out,
                                WalEnd::Damaged {
                                    last_good: id.saturating_sub(1),
                                    max_seen: id,
                                    reason: "wal_id mismatch".into(),
                                },
                            );
                        }
                        if id > floor && h.prev_crc != prev_crc {
                            return (
                                out,
                                WalEnd::Damaged {
                                    last_good: id.saturating_sub(1),
                                    max_seen: id,
                                    reason: "prev_crc mismatch".into(),
                                },
                            );
                        }
                        last_seq = h.last_seq;
                        prev_crc = crc;
                        out.push((h, recs, crc));
                        id += 1;
                    }
                    Err(reason) => {
                        return (
                            out,
                            WalEnd::Damaged {
                                last_good: id.saturating_sub(1),
                                max_seen: id,
                                reason,
                            },
                        )
                    }
                },
                Ok(None) => {
                    // If a later segment exists within the look-ahead window,
                    // this is a gap/damage. A transient error on the look-ahead
                    // must not be treated as a clean end.
                    let mut max_seen = id.saturating_sub(1);
                    let mut gap = false;
                    for ahead in 1..=64u64 {
                        match self.get_bytes(&self.paths.wal(id + ahead)).await {
                            Ok(Some(_)) => {
                                gap = true;
                                max_seen = max_seen.max(id + ahead);
                            }
                            Ok(None) => continue,
                            Err(e) if is_transient_store_error(&e) => {
                                return (
                                    out,
                                    WalEnd::Transient {
                                        last_good: id.saturating_sub(1),
                                        reason: e.to_string(),
                                    },
                                );
                            }
                            Err(_) => continue,
                        }
                    }
                    if gap {
                        return (
                            out,
                            WalEnd::Damaged {
                                last_good: id.saturating_sub(1),
                                max_seen,
                                reason: "gap in WAL".into(),
                            },
                        );
                    }
                    return (
                        out,
                        WalEnd::Clean {
                            next_id: id,
                            prev_crc,
                            last_seq,
                        },
                    );
                }
                Err(e) => {
                    if is_transient_store_error(&e) {
                        return (
                            out,
                            WalEnd::Transient {
                                last_good: id.saturating_sub(1),
                                reason: e.to_string(),
                            },
                        );
                    }
                    return (
                        out,
                        WalEnd::Damaged {
                            last_good: id.saturating_sub(1),
                            max_seen: id,
                            reason: e.to_string(),
                        },
                    );
                }
            }
        }
        (
            out,
            WalEnd::Clean {
                next_id: id,
                prev_crc,
                last_seq,
            },
        )
    }
}

#[cfg(test)]
#[path = "../tests/persist2_io.rs"]
mod tests;
