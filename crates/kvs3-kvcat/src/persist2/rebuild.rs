//! AV-12 rebuild: reconstruct v2 shards/MANIFEST from data-bucket object
//! metadata (HEAD) after metadata loss. Never deletes invalid objects.

use std::sync::Arc;

use futures::StreamExt;
use kvs3_common::key::parse_object_key;
use kvs3_common::s3::ObjectStore;

use super::format::{load_manifest, ObjRec, ShardRec, HISTORY_MAX, STATE_PRESENT};
use super::runtime::{key_string_to_id, V2Runtime};
use crate::config::Config;

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct RebuildReport {
    pub ns: String,
    pub scanned: u64,
    pub adopted: u64,
    pub rejected: u64,
    pub dry_run: bool,
    pub wrote: bool,
}

#[allow(clippy::too_many_arguments)]
pub async fn rebuild_ns(
    store: Arc<dyn ObjectStore>,
    meta_bucket: &str,
    bucket: &str,
    ns: &str,
    dry_run: bool,
    force: bool,
    concurrency: usize,
    now_ms: u64,
) -> Result<RebuildReport, String> {
    let existing = load_manifest(&store, meta_bucket, bucket, ns).await?;
    if existing.is_some() && !force && !dry_run {
        return Err(format!(
            "MANIFEST for ns {ns} already exists; pass --force to rebuild"
        ));
    }
    let prefix = format!("kv/{ns}/");
    let mut keys: Vec<(String, Option<u64>, u64)> = Vec::new();
    let mut token: Option<String> = None;
    loop {
        let res = store
            .list(bucket, Some(&prefix), Some(1000), token.as_deref())
            .await
            .map_err(|e| e.to_string())?;
        if res.status != 200 {
            return Err(format!("list status {}", res.status));
        }
        for e in res.keys {
            if e.key.starts_with(&prefix) && e.key.ends_with(".kv") {
                keys.push((e.key, e.last_modified, e.size));
            }
        }
        match res.next_token {
            Some(t) => token = Some(t),
            None => break,
        }
    }
    let mut report = RebuildReport {
        ns: ns.to_string(),
        scanned: keys.len() as u64,
        dry_run,
        ..Default::default()
    };
    let results: Vec<Option<ObjRec>> = futures::stream::iter(keys)
        .map(|(obj_key, last_mod, size)| {
            let store = store.clone();
            let ns = ns.to_string();
            async move {
                let Ok((got_ns, hash, group)) = parse_object_key(&obj_key) else {
                    return None;
                };
                if got_ns != ns {
                    return None;
                }
                let head = store.head(bucket, &obj_key).await.ok()?;
                if head.status != 200 {
                    return None;
                }
                let meta = crate::reconcile::parse_adopt_meta(&ns, &obj_key, &head)?;
                let hdr_len = head
                    .headers
                    .get("content-length")
                    .and_then(|v| v.parse::<u32>().ok());
                if let Some(hl) = hdr_len {
                    if hl != meta.len || hl as u64 != size {
                        return None;
                    }
                }
                let kid = crate::reconcile::key_id_from_object_key(&obj_key)?;
                let key = key_string_to_id(&kid)?;
                let parent = if meta.parent.is_empty() || meta.parent == "-" {
                    [0u8; 36]
                } else {
                    key_string_to_id(&meta.parent).unwrap_or([0u8; 36])
                };
                let _ = (hash, group);
                let xxh3 = u64::from_str_radix(&meta.xxh3, 16).unwrap_or(0);
                let t_store_ms = last_mod.unwrap_or(now_ms);
                let class = match meta.class.as_str() {
                    "session" => 1,
                    "shared" => 2,
                    _ => 0,
                };
                let durability = if meta.durability.eq_ignore_ascii_case("temp") {
                    1
                } else {
                    0
                };
                Some(ObjRec {
                    key,
                    parent,
                    pos: meta.pos,
                    len: meta.len,
                    xxh3,
                    t_store_ms,
                    t_access_s: (t_store_ms / 1000) as u32,
                    gen: 1,
                    mod_seq: 0,
                    state: STATE_PRESENT,
                    class,
                    durability,
                    flags: if meta.seg.is_empty() { 0 } else { 1 << 1 },
                    tomb_at_s: 0,
                    seg_ref: 0,
                    seg_row: meta.seg_off.min(u16::MAX as u32) as u16,
                    ext_seg: meta.seg.clone(),
                    ext_seg_off: meta.seg_off,
                    ext_mac: meta.mac.clone(),
                })
            }
        })
        .buffer_unordered(concurrency.max(1))
        .collect()
        .await;
    let mut recs: Vec<ObjRec> = Vec::new();
    for r in results {
        match r {
            Some(rec) => {
                report.adopted += 1;
                recs.push(rec);
            }
            None => report.rejected += 1,
        }
    }
    if dry_run {
        return Ok(report);
    }
    let epoch = existing
        .as_ref()
        .map(|(m, _)| m.writer_epoch)
        .unwrap_or(0)
        .max(now_ms / 1000)
        .saturating_add(1)
        .max(1);
    let mut rt =
        V2Runtime::open(store.clone(), meta_bucket, bucket, ns, epoch, now_ms, 128).await?;
    let wal_floor = rt.next_wal.max(1);
    rt.manifest.role = "primary".to_string();
    rt.manifest.life = "active".to_string();
    rt.manifest.frozen_at_ms = 0;
    rt.manifest.truncated = false;
    rt.manifest.writer_epoch = epoch;
    rt.manifest.timeline = epoch;
    rt.manifest.fork_seq = 0;
    rt.manifest.descriptor = serde_json::Value::Null;
    rt.manifest
        .history
        .push(super::format::HistoryEntry { t: epoch, f: 0 });
    if rt.manifest.history.len() > HISTORY_MAX {
        let d = rt.manifest.history.len() - HISTORY_MAX;
        rt.manifest.history.drain(0..d);
    }
    let mut shards: Vec<Vec<ObjRec>> = vec![Vec::new(); 256];
    for r in &recs {
        shards[r.key[0] as usize].push(r.clone());
    }
    rt.manifest.shards.resize(256, ShardRec::default());
    for (shard, list) in shards.iter().enumerate() {
        if list.is_empty() {
            rt.manifest.shards[shard] = ShardRec {
                e: epoch,
                s: 0,
                n: 0,
                l: 0,
                c: 0,
            };
            continue;
        }
        rt.checkpoint_shard(shard as u8, list, 0, now_ms).await?;
    }
    rt.manifest.wal_floor = wal_floor;
    rt.commit_manifest(now_ms).await?;
    report.wrote = true;
    let _ = Config::default();
    Ok(report)
}
