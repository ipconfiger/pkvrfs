use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use futures::stream::{FuturesUnordered, StreamExt};
use kvs3_common::key::{object_key_from_offload, object_key_from_offload_into, segment_object_key};
use kvs3_common::proto::ObjMeta;
use kvs3_common::s3::{CreateMultipartResult, ObjectStore, RdmaHeaders, UploadPartRdmaResult};
use kvs3_common::xxh3::{kv_mac_hex_with_key, kv_mac_key_from_secret, xxh3_hex};

use crate::kvcat_client::{ClaimStatus, KvcatError};
use crate::{
    classify, complete, get_kvcat, get_s3, key_id_string, mono_now_ms, note_put,
    refresh_s3_credentials, CompletionData, EngineInner, JobKind, PutJob, CLAIM_TTL_S,
    FAIL_CANCELLED, FAIL_CONFIG, FAIL_LOCAL, FAIL_OK, FAIL_SKIPPED, FAIL_TRANSIENT,
};

fn note_result_codes(inner: &EngineInner, codes: &[u8], elapsed_s: f64) {
    for code in [
        FAIL_OK,
        FAIL_CANCELLED,
        FAIL_TRANSIENT,
        FAIL_LOCAL,
        FAIL_CONFIG,
        FAIL_SKIPPED,
    ] {
        let rows = codes.iter().filter(|&&c| c == code).count() as u64;
        if rows > 0 {
            note_put(inner, code, rows, elapsed_s);
        }
    }
}

fn log_store_truncated(job_id: u64, rows: usize, written: usize, cause: &str) {
    let written_s = written.to_string();
    let rows_s = rows.to_string();
    let job_s = job_id.to_string();
    let ctx = kvs3_common::obs::LogCtx {
        job_id,
        ..Default::default()
    };
    kvs3_common::obs::log_event(
        "store_truncated",
        "warn",
        &ctx,
        cause,
        &[
            ("job_id", &job_s),
            ("rows", &rows_s),
            ("written", &written_s),
            ("cause", cause),
        ],
    );
}

struct WriteBytesGuard {
    inner: Arc<EngineInner>,
    bytes: u64,
}

impl Drop for WriteBytesGuard {
    fn drop(&mut self) {
        let mut b = self.inner.budget.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        b.inflight_write_bytes = b.inflight_write_bytes.saturating_sub(self.bytes);
    }
}

/// Job-level write token reservation guard. On drop, tokens reserved for keys
/// that were not successfully written are refunded exactly once (Drop-safe for
/// early returns, cancellations and panics). When budget enforcement is off no
/// guard is created at all.
struct WriteBudgetGuard {
    inner: Arc<EngineInner>,
    reserved: u64,
    consumed: u64,
}

impl WriteBudgetGuard {
    fn new(inner: Arc<EngineInner>, reserved: u64) -> Self {
        Self {
            inner,
            reserved,
            consumed: 0,
        }
    }

    fn settle(&mut self, consumed_bytes: u64) {
        self.consumed = consumed_bytes.min(self.reserved);
    }
}

impl Drop for WriteBudgetGuard {
    fn drop(&mut self) {
        let refund = self.reserved.saturating_sub(self.consumed);
        if refund == 0 {
            return;
        }
        {
            let mut b = self.inner.budget.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            b.refund_write(refund, mono_now_ms());
        }
        self.inner.metrics.add_write_budget_refunded(refund);
    }
}

fn remove_pending(inner: &Arc<EngineInner>, keys: &[Vec<u8>]) {
    let mut p = inner.presence.write().unwrap_or_else(|e| {
        kvs3_sync::lock::note_poison();
        e.into_inner()
    });
    for key in keys {
        p.remove_pending_write_raw(key);
    }
}

struct KeyResult {
    idx: usize,
    code: u8,
    success: bool,
    publish: Option<ObjMeta>,
}

struct UploadTask {
    inner: Arc<EngineInner>,
    job: Arc<PutJob>,
    region: Arc<crate::slots::SlotRegion>,
    s3: Arc<kvs3_common::s3::http1::S3Store>,
    mac_key: Option<[u8; 32]>,
    key_id_final: String,
    idx: usize,
    slot: i32,
}

struct SegmentMember {
    idx: usize,
    key_id_final: String,
    slot: i32,
}

struct SegmentTask {
    inner: Arc<EngineInner>,
    job: Arc<PutJob>,
    region: Arc<crate::slots::SlotRegion>,
    s3: Arc<kvs3_common::s3::http1::S3Store>,
    mac_key: Option<[u8; 32]>,
    durability: String,
    members: Vec<SegmentMember>,
    seq: u32,
}

enum UploadGroupTask {
    Single(UploadTask),
    Segment(SegmentTask),
}

fn final_key_id(job: &PutJob, kids: &[Option<String>], idx: usize) -> String {
    if job.meta[idx].key.is_empty() {
        kids[idx].clone().unwrap_or_default()
    } else {
        job.meta[idx].key.as_str().to_string()
    }
}

fn segment_writes_enabled(inner: &EngineInner) -> bool {
    inner.cfg.io.segment_max_chunks >= 2
        && inner.cfg.rdma.resolved_mode == crate::config::TransportMode::Http
}

/// Partition upload indices (preserving original order) into contiguous
/// segment groups bounded by row count and byte size. Single-row groups stay
/// on the legacy per-key PUT path.
pub(crate) fn group_upload_indices(
    upload_indices: &[usize],
    max_chunks: usize,
    max_bytes: u64,
    row_bytes: usize,
) -> Vec<Vec<usize>> {
    let mut groups = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    let mut cur_bytes = 0u64;
    for &idx in upload_indices {
        let add = row_bytes as u64;
        let full = !cur.is_empty()
            && (cur.len() >= max_chunks || cur_bytes.saturating_add(add) > max_bytes);
        if full {
            groups.push(std::mem::take(&mut cur));
            cur_bytes = 0;
        }
        cur.push(idx);
        cur_bytes = cur_bytes.saturating_add(add);
    }
    if !cur.is_empty() {
        groups.push(cur);
    }
    groups
}

/// Partition indices like `group_upload_indices`, but never pack keys with
/// different resolved durability classes into one segment object (segment
/// headers/bucket/published durability are per group).
pub(crate) fn group_upload_indices_by_durability(
    upload_indices: &[usize],
    max_chunks: usize,
    max_bytes: u64,
    row_bytes: usize,
    durability_of: &[String],
) -> Vec<Vec<usize>> {
    let mut groups = Vec::new();
    let mut run: Vec<usize> = Vec::new();
    let mut run_durability: Option<&str> = None;
    for &idx in upload_indices {
        let durability = durability_of.get(idx).map(String::as_str).unwrap_or("");
        if !run.is_empty() && run_durability != Some(durability) {
            groups.extend(group_upload_indices(&run, max_chunks, max_bytes, row_bytes));
            run.clear();
        }
        run_durability = Some(durability);
        run.push(idx);
    }
    if !run.is_empty() {
        groups.extend(group_upload_indices(&run, max_chunks, max_bytes, row_bytes));
    }
    groups
}

fn fail_results(members: &[SegmentMember], code: u8) -> Vec<KeyResult> {
    members
        .iter()
        .map(|m| KeyResult {
            idx: m.idx,
            code,
            success: false,
            publish: None,
        })
        .collect()
}

async fn fallback_upload_members(
    inner: &Arc<EngineInner>,
    job: &Arc<PutJob>,
    region: &Arc<crate::slots::SlotRegion>,
    s3: &Arc<kvs3_common::s3::http1::S3Store>,
    mac_key: Option<[u8; 32]>,
    members: Vec<SegmentMember>,
) -> Vec<KeyResult> {
    let mut out = Vec::with_capacity(members.len());
    for m in members {
        out.push(
            upload_one(UploadTask {
                inner: inner.clone(),
                job: job.clone(),
                region: region.clone(),
                s3: s3.clone(),
                mac_key,
                key_id_final: m.key_id_final,
                idx: m.idx,
                slot: m.slot,
            })
            .await,
        );
    }
    out
}

/// Best-effort single-object delete for abandoned segment objects. Any
/// failure/timeout is ignored (no metric); the unique segment key cannot
/// alias a published object because the caller only invokes this when the
/// segment was never used for publication.
async fn delete_object_best_effort(
    s3: &kvs3_common::s3::http1::S3Store,
    bucket: &str,
    obj_key: &str,
) {
    let _ = tokio::time::timeout(
        Duration::from_millis(1000),
        s3.delete_objects(bucket, &[obj_key.to_string()]),
    )
    .await;
}

/// Account uploaded-but-discarded logical bytes as orphans and best-effort
/// delete segment objects owned only by discarded keys. Legacy single-key
/// objects are never deleted here: they may overwrite an existing same-key
/// object. Segments shared with any retained/published key are kept.
async fn cleanup_discarded_uploads(
    inner: &Arc<EngineInner>,
    discarded: &[ObjMeta],
    retained: &[ObjMeta],
) {
    let orphan_bytes: u64 = discarded.iter().map(|p| p.len as u64).sum();
    if orphan_bytes > 0 {
        inner.metrics.add_put_orphan_bytes(orphan_bytes);
    }
    let mut retained_segs: HashSet<(String, String)> = HashSet::new();
    for p in retained {
        if !p.seg.is_empty() {
            retained_segs.insert((
                inner.put_bucket_for(&p.durability).to_string(),
                p.seg.clone(),
            ));
        }
    }
    let mut discarded_segs: HashSet<(String, String)> = HashSet::new();
    for p in discarded {
        if !p.seg.is_empty() {
            discarded_segs.insert((
                inner.put_bucket_for(&p.durability).to_string(),
                p.seg.clone(),
            ));
        }
    }
    discarded_segs.retain(|seg| !retained_segs.contains(seg));
    if discarded_segs.is_empty() {
        return;
    }
    let Ok(s3) = get_s3(inner) else {
        return;
    };
    for (bucket, seg) in discarded_segs {
        delete_object_best_effort(&s3, &bucket, &seg).await;
    }
}

async fn upload_segment_group(task: SegmentTask) -> Vec<KeyResult> {
    let SegmentTask {
        inner,
        job,
        region,
        s3,
        mac_key,
        durability,
        members,
        seq,
    } = task;
    let job_deadline = job.deadline;
    let key_count = members.len();
    if inner.closed.load(std::sync::atomic::Ordering::Relaxed)
        || inner.write_cancel_requested()
        || Instant::now() >= job_deadline
    {
        note_put(&inner, FAIL_CANCELLED, key_count as u64, 0.0);
        return fail_results(&members, FAIL_CANCELLED);
    }
    if !inner.is_write_ready() {
        return fail_results(&members, FAIL_SKIPPED);
    }
    let row_bytes = inner.row_bytes;
    let mut slices_ok = true;
    for m in &members {
        match region.slot_slice(m.slot) {
            Ok(b) if b.len() == row_bytes => {}
            _ => {
                slices_ok = false;
                break;
            }
        }
    }
    let first_key = &job.keys[members[0].idx];
    if !slices_ok || first_key.len() < 32 {
        return fallback_upload_members(&inner, &job, &region, &s3, mac_key, members).await;
    }
    let permit = match tokio::time::timeout_at(job_deadline.into(), inner.put_gate.acquire()).await
    {
        Ok(p) => p,
        _ => {
            let code = if Instant::now() >= job_deadline {
                FAIL_CANCELLED
            } else {
                FAIL_TRANSIENT
            };
            note_put(&inner, code, key_count as u64, 0.0);
            return fail_results(&members, code);
        }
    };
    let bucket = inner.put_bucket_for(&durability).to_string();
    let ts_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let inst16 = xxh3_hex(inner.cfg.instance_id.as_bytes());
    let job_id_s = job.job_id.to_string();
    let seg_key =
        match segment_object_key(&job.ns_id, &first_key[..32], ts_ms, &inst16, &job_id_s, seq) {
            Ok(k) => k,
            Err(_) => {
                drop(permit);
                return fallback_upload_members(&inner, &job, &region, &s3, mac_key, members).await;
            }
        };
    let mut body = Vec::with_capacity(row_bytes.saturating_mul(key_count));
    let mut publishes = Vec::with_capacity(key_count);
    let mut build_ok = true;
    for m in &members {
        let slice = match region.slot_slice(m.slot) {
            Ok(b) if b.len() == row_bytes => b,
            _ => {
                build_ok = false;
                break;
            }
        };
        let seg_off = body.len();
        if seg_off > u32::MAX as usize {
            build_ok = false;
            break;
        }
        let xxh3 = xxh3_hex(slice);
        let mac = match mac_key.as_ref() {
            Some(key) => kv_mac_hex_with_key(key, &job.ns_id, &m.key_id_final, &xxh3),
            None => String::new(),
        };
        let meta = &job.meta[m.idx];
        publishes.push(ObjMeta {
            key: m.key_id_final.clone(),
            len: row_bytes as u32,
            pos: meta.pos,
            parent: meta.parent.as_str().to_string(),
            class: meta.class.as_str().to_string(),
            xxh3,
            durability: durability.clone(),
            seg: seg_key.clone(),
            seg_off: seg_off as u32,
            mac,
        });
        body.extend_from_slice(slice);
    }
    if !build_ok {
        drop(permit);
        return fallback_upload_members(&inner, &job, &region, &s3, mac_key, members).await;
    }
    let total_bytes = body.len() as u64;
    let chunks = key_count as u64;
    let mut headers = BTreeMap::new();
    headers.insert("kv-seg".to_string(), "1".to_string());
    headers.insert("kv-ns".to_string(), job.ns_id.clone());
    headers.insert("kv-writer".to_string(), inner.cfg.instance_id.clone());
    headers.insert("kv-row".to_string(), row_bytes.to_string());
    headers.insert("kv-chunks".to_string(), key_count.to_string());
    headers.insert("kv-durability".to_string(), durability.clone());
    let mut attempt = 0u32;
    let mut success = false;
    let mut last_status = 0u16;
    let mut cancelled = false;
    let mut refreshed = false;
    let mut current_s3 = s3.clone();
    let mut last_elapsed = 0.0f64;
    loop {
        attempt += 1;
        let now_i = Instant::now();
        if now_i >= job_deadline {
            cancelled = true;
            break;
        }
        if inner.closed.load(std::sync::atomic::Ordering::Relaxed) || inner.write_cancel_requested()
        {
            cancelled = true;
            break;
        }
        let attempt_start = Instant::now();
        let call_deadline = now_i
            + Duration::from_millis(inner.cfg.io.put_timeout_ms)
                .min(job_deadline.saturating_duration_since(now_i));
        inner.metrics.add_put_attempt(total_bytes);
        let res = tokio::time::timeout_at(
            call_deadline.into(),
            current_s3.put(&bucket, &seg_key, &body, &headers),
        )
        .await;
        last_elapsed = attempt_start.elapsed().as_secs_f64();
        match res {
            Ok(Ok(r)) if r.status == 200 => {
                success = true;
                break;
            }
            Ok(Ok(r)) if (r.status == 401 || r.status == 403) && !refreshed && attempt < 3 => {
                refreshed = true;
                crate::logging::log_raw(format!(
                    "kvs3-engine: segment PUT status {}; reloading credentials and retrying once",
                    r.status
                ));
                if refresh_s3_credentials(&inner).is_ok() {
                    if let Ok(s3b) = get_s3(&inner) {
                        current_s3 = s3b;
                        continue;
                    }
                }
                last_status = r.status;
                break;
            }
            Ok(Ok(r)) => {
                last_status = r.status;
                if (r.status == 503 || r.status == 429)
                    && attempt <= 2
                    && Instant::now() < job_deadline
                {
                    inner.note_put_congestion();
                    let backoff = if attempt == 1 { 100 } else { 300 };
                    tokio::time::sleep(Duration::from_millis(backoff)).await;
                    continue;
                }
                break;
            }
            Err(_) => {
                if Instant::now() >= job_deadline {
                    cancelled = true;
                }
                last_status = 0;
                break;
            }
            Ok(Err(kvs3_common::s3::StoreError::Timeout(_))) => {
                if Instant::now() >= job_deadline {
                    cancelled = true;
                }
                last_status = 0;
                break;
            }
            Ok(Err(_)) => {
                last_status = 0;
                break;
            }
        }
    }
    drop(permit);
    if success {
        inner.metrics.add_put_segment(chunks);
        inner.metrics.add_put_bytes(total_bytes);
        inner
            .metrics
            .add_put_objects_for_durability(&durability, chunks);
        note_put(&inner, FAIL_OK, chunks, last_elapsed);
        return members
            .into_iter()
            .zip(publishes)
            .map(|(m, p)| KeyResult {
                idx: m.idx,
                code: FAIL_OK,
                success: true,
                publish: Some(p),
            })
            .collect();
    }
    if cancelled {
        note_put(&inner, FAIL_CANCELLED, key_count as u64, last_elapsed);
        return fail_results(&members, FAIL_CANCELLED);
    }
    crate::logging::log_raw(format!(
        "kvs3-engine: segment PUT failed (status {last_status}) for bucket {bucket}; falling back to per-key HTTP PUTs"
    ));
    inner.metrics.inc_put_seg_fallback();
    if (400..500).contains(&last_status) {
        // A rejected segment PUT (e.g. 403 missing seg/* permission) never
        // created the object: count a config error and do not charge orphan
        // bytes for a write that did not land.
        inner.record_config_error(&format!(
            "segment PUT status {last_status} for bucket {bucket} (seg/* permission?)"
        ));
    } else {
        inner.metrics.add_put_orphan_bytes(total_bytes);
    }
    delete_object_best_effort(&current_s3, &bucket, &seg_key).await;
    fallback_upload_members(&inner, &job, &region, &s3, mac_key, members).await
}

async fn run_upload_group(task: UploadGroupTask) -> Vec<KeyResult> {
    match task {
        UploadGroupTask::Single(t) => vec![upload_one(t).await],
        UploadGroupTask::Segment(t) => upload_segment_group(t).await,
    }
}

enum RdmaPutAction {
    /// Object created and verified through multipart staging.
    Success,
    /// Safe to write the object with a plain HTTP PUT.
    Fallback,
    /// Definitive failure; do not issue an HTTP PUT (avoids duplicate writes).
    Fail(u8),
    /// Job cancelled/draining/closed/deadline expired during RDMA staging.
    Cancelled,
}

fn rdma_put_cancelled(inner: &EngineInner, job_deadline: Instant) -> bool {
    inner.closed.load(std::sync::atomic::Ordering::Relaxed)
        || inner.write_cancel_requested()
        || Instant::now() >= job_deadline
}

fn put_call_deadline(inner: &EngineInner, job_deadline: Instant) -> Instant {
    let now = Instant::now();
    now + Duration::from_millis(inner.cfg.io.put_timeout_ms)
        .min(job_deadline.saturating_duration_since(now))
}

async fn abort_best_effort(
    s3: &kvs3_common::s3::http1::S3Store,
    bucket: &str,
    obj_key: &str,
    upload_id: &str,
) {
    let _ = tokio::time::timeout(
        Duration::from_millis(1000),
        s3.abort_multipart(bucket, obj_key, upload_id),
    )
    .await;
}

/// Safe RustFS NIXL RDMA PUT staging:
///   CreateMultipartUpload -> RDMA UploadPart (part 1) -> CompleteMultipartUpload.
///
/// The object key is only created by CompleteMultipartUpload, so a declined
/// or uncertain UploadPart can always be aborted and retried as a normal HTTP
/// PUT without risk of a 0-byte poison object. A direct PutObject RDMA is
/// never issued.
#[allow(clippy::too_many_arguments)]
async fn try_rdma_put(
    inner: &Arc<EngineInner>,
    s3: &kvs3_common::s3::http1::S3Store,
    bucket: &str,
    transport: &dyn crate::rdma::RdmaTransport,
    region: &crate::slots::SlotRegion,
    slot: i32,
    obj_key: &str,
    headers: &BTreeMap<String, String>,
    expected_len: usize,
    job_deadline: Instant,
) -> RdmaPutAction {
    let slot_addr = match region.slot_addr(slot) {
        Ok(a) => a,
        Err(_) => return RdmaPutAction::Fail(FAIL_LOCAL),
    };
    let rdma_headers = match transport.request_headers(slot_addr, expected_len) {
        Ok(h) => RdmaHeaders {
            agent: h.agent,
            metadata: h.metadata,
            buffer: h.buffer,
        },
        Err(e) => {
            crate::logging::log_raw(format!(
                "kvs3-engine: RDMA PUT headers unavailable ({e}); using HTTP PUT"
            ));
            inner.metrics.inc_rdma_put_fallback();
            inner.note_rdma_failure();
            return RdmaPutAction::Fallback;
        }
    };
    if rdma_put_cancelled(inner, job_deadline) {
        return RdmaPutAction::Cancelled;
    }
    let create_res = tokio::time::timeout_at(
        put_call_deadline(inner, job_deadline).into(),
        s3.create_multipart(bucket, obj_key, headers),
    )
    .await;
    let upload_id = match create_res {
        Ok(Ok(CreateMultipartResult {
            status: 200,
            upload_id: Some(id),
        })) => id,
        Ok(Ok(CreateMultipartResult { status, .. })) => {
            crate::logging::log_raw(format!(
                "kvs3-engine: RDMA CreateMultipartUpload status {status} for bucket {bucket}; falling back to HTTP PUT"
            ));
            if rdma_put_cancelled(inner, job_deadline) {
                return RdmaPutAction::Cancelled;
            }
            inner.metrics.inc_rdma_put_fallback();
            inner.note_rdma_failure();
            return RdmaPutAction::Fallback;
        }
        Ok(Err(e)) => {
            crate::logging::log_raw(format!(
                "kvs3-engine: RDMA CreateMultipartUpload error ({e}) for bucket {bucket}; falling back to HTTP PUT"
            ));
            if rdma_put_cancelled(inner, job_deadline) {
                return RdmaPutAction::Cancelled;
            }
            inner.metrics.inc_rdma_put_fallback();
            inner.note_rdma_failure();
            return RdmaPutAction::Fallback;
        }
        Err(_) => {
            crate::logging::log_raw(format!(
                "kvs3-engine: RDMA CreateMultipartUpload timeout for bucket {bucket}; falling back to HTTP PUT"
            ));
            if rdma_put_cancelled(inner, job_deadline) {
                return RdmaPutAction::Cancelled;
            }
            inner.metrics.inc_rdma_put_fallback();
            inner.note_rdma_failure();
            return RdmaPutAction::Fallback;
        }
    };
    if rdma_put_cancelled(inner, job_deadline) {
        abort_best_effort(s3, bucket, obj_key, &upload_id).await;
        return RdmaPutAction::Cancelled;
    }
    // UploadPart: single attempt, empty HTTP body, three NIXL headers signed.
    // Count this as one actual PUT data attempt (row bytes); an eventual HTTP
    // fallback/retry adds its own attempts independently.
    inner.metrics.add_put_attempt(expected_len as u64);
    let part_res = match tokio::time::timeout_at(
        put_call_deadline(inner, job_deadline).into(),
        s3.upload_part_rdma(bucket, obj_key, &upload_id, 1, &rdma_headers, expected_len),
    )
    .await
    {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => UploadPartRdmaResult::Uncertain {
            reason: e.to_string(),
        },
        Err(_) => UploadPartRdmaResult::Uncertain {
            reason: "upload part timeout".into(),
        },
    };
    let etag = match part_res {
        UploadPartRdmaResult::RdmaPartOk { etag } => etag,
        UploadPartRdmaResult::Declined { status } => {
            crate::logging::log_raw(format!(
                "kvs3-engine: RDMA UploadPart declined (status {status}) for bucket {bucket}; aborting multipart and falling back to HTTP PUT"
            ));
            inner.metrics.inc_rdma_put_decline();
            inner.metrics.inc_rdma_put_fallback();
            inner.note_rdma_failure();
            abort_best_effort(s3, bucket, obj_key, &upload_id).await;
            return RdmaPutAction::Fallback;
        }
        UploadPartRdmaResult::Uncertain { reason } => {
            inner.metrics.inc_rdma_put_uncertain();
            inner.note_rdma_failure();
            let wait_ms = crate::rdma_uncertain_wait_ms(&inner.cfg);
            crate::logging::log_raw(format!(
                "kvs3-engine: RDMA UploadPart uncertain ({reason}) for bucket {bucket}; waiting {wait_ms}ms for source buffer window before abort/fallback"
            ));
            // The server/NIC may still be reading the slot buffer. RustFS
            // NIXL S3-over-RDMA is server-initiated and the client has no
            // NIXL transfer descriptor/batch completion to submit, so wait
            // the full bounded transfer+margin window while this task keeps
            // the slot and region alive, even if the job was already
            // cancelled. Never shorten this wait.
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            abort_best_effort(s3, bucket, obj_key, &upload_id).await;
            if rdma_put_cancelled(inner, job_deadline) {
                return RdmaPutAction::Cancelled;
            }
            inner.metrics.inc_rdma_put_fallback();
            return RdmaPutAction::Fallback;
        }
    };
    if rdma_put_cancelled(inner, job_deadline) {
        abort_best_effort(s3, bucket, obj_key, &upload_id).await;
        return RdmaPutAction::Cancelled;
    }
    let parts = [(1u32, etag)];
    let complete_res = match tokio::time::timeout_at(
        put_call_deadline(inner, job_deadline).into(),
        s3.complete_multipart(bucket, obj_key, &upload_id, &parts),
    )
    .await
    {
        Ok(Ok(status)) => Ok(status),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("complete timeout".into()),
    };
    match complete_res {
        Ok(200) => {
            inner.note_rdma_success();
            RdmaPutAction::Success
        }
        Ok(status) if (400..500).contains(&status) && status != 408 && status != 429 => {
            // CompleteMultipartUpload rejected the completion: the object key
            // is confirmed not created, so an HTTP PUT fallback is safe.
            crate::logging::log_raw(format!(
                "kvs3-engine: RDMA CompleteMultipartUpload status {status} for bucket {bucket}; aborting and falling back to HTTP PUT"
            ));
            abort_best_effort(s3, bucket, obj_key, &upload_id).await;
            if rdma_put_cancelled(inner, job_deadline) {
                return RdmaPutAction::Cancelled;
            }
            inner.metrics.inc_rdma_put_fallback();
            inner.note_rdma_failure();
            RdmaPutAction::Fallback
        }
        Ok(status) => {
            // 5xx/408/429 or unexpected status: the server may have created
            // the object; do not issue a second PUT. Abort best-effort and fail.
            crate::logging::log_raw(format!(
                "kvs3-engine: RDMA CompleteMultipartUpload uncertain status {status} for bucket {bucket}; not falling back"
            ));
            abort_best_effort(s3, bucket, obj_key, &upload_id).await;
            inner.metrics.inc_rdma_put_uncertain();
            inner.note_rdma_failure();
            if rdma_put_cancelled(inner, job_deadline) {
                RdmaPutAction::Cancelled
            } else {
                RdmaPutAction::Fail(FAIL_TRANSIENT)
            }
        }
        Err(reason) => {
            // Timeout/IO/incomplete response: the completion outcome is
            // ambiguous, so never fall back to a duplicate HTTP PUT.
            crate::logging::log_raw(format!(
                "kvs3-engine: RDMA CompleteMultipartUpload uncertain error ({reason}) for bucket {bucket}; not falling back"
            ));
            abort_best_effort(s3, bucket, obj_key, &upload_id).await;
            inner.metrics.inc_rdma_put_uncertain();
            inner.note_rdma_failure();
            if rdma_put_cancelled(inner, job_deadline) {
                RdmaPutAction::Cancelled
            } else {
                RdmaPutAction::Fail(FAIL_TRANSIENT)
            }
        }
    }
}

async fn upload_one(task: UploadTask) -> KeyResult {
    let UploadTask {
        inner,
        job,
        region,
        s3,
        mac_key,
        key_id_final,
        idx,
        slot,
    } = task;
    let job_deadline = job.deadline;
    if inner.closed.load(std::sync::atomic::Ordering::Relaxed)
        || inner.write_cancel_requested()
        || Instant::now() >= job_deadline
    {
        note_put(&inner, FAIL_CANCELLED, 1, 0.0);
        return KeyResult {
            idx,
            code: FAIL_CANCELLED,
            success: false,
            publish: None,
        };
    }
    if !inner.is_write_ready() {
        return KeyResult {
            idx,
            code: FAIL_SKIPPED,
            success: false,
            publish: None,
        };
    }
    // Single borrowed slot slice held across the upload await; the task owns
    // an Arc<SlotRegion> so the region stays alive for the whole job.
    let body = match region.slot_slice(slot) {
        Ok(b) => b,
        Err(_) => {
            note_put(&inner, FAIL_LOCAL, 1, 0.0);
            return KeyResult {
                idx,
                code: FAIL_LOCAL,
                success: false,
                publish: None,
            };
        }
    };
    let permit = match tokio::time::timeout_at(job_deadline.into(), inner.put_gate.acquire()).await
    {
        Ok(p) => p,
        _ => {
            let code = if Instant::now() >= job_deadline {
                FAIL_CANCELLED
            } else {
                FAIL_TRANSIENT
            };
            note_put(&inner, code, 1, 0.0);
            return KeyResult {
                idx,
                code,
                success: false,
                publish: None,
            };
        }
    };
    let meta = &job.meta[idx];
    let xxh3 = xxh3_hex(body);
    let durability = inner
        .cfg
        .write_policy
        .durability_for_class(meta.class.as_str())
        .to_string();
    let bucket = inner.put_bucket_for(&durability).to_string();
    let mut headers = BTreeMap::new();
    headers.insert("kv-fmt".to_string(), "1".to_string());
    headers.insert("kv-ns".to_string(), job.ns_id.clone());
    headers.insert("kv-key".to_string(), key_id_final.clone());
    headers.insert("kv-len".to_string(), inner.row_bytes.to_string());
    headers.insert("kv-xxh3".to_string(), xxh3.clone());
    headers.insert("kv-pos".to_string(), meta.pos.to_string());
    headers.insert("kv-parent".to_string(), meta.parent.as_str().to_string());
    headers.insert("kv-writer".to_string(), inner.cfg.instance_id.clone());
    headers.insert("kv-class".to_string(), meta.class.as_str().to_string());
    headers.insert("kv-durability".to_string(), durability.clone());
    if let Some(key) = mac_key.as_ref() {
        headers.insert(
            "kv-mac".to_string(),
            kv_mac_hex_with_key(key, &job.ns_id, &key_id_final, &xxh3),
        );
    }
    let mut obj_buf = [0u8; 512];
    let obj_owned: String;
    let obj_key: &str = match object_key_from_offload_into(&job.ns_id, &job.keys[idx], &mut obj_buf)
    {
        Ok(n) => match std::str::from_utf8(&obj_buf[..n]) {
            Ok(s) => s,
            Err(_) => {
                return KeyResult {
                    idx,
                    code: FAIL_LOCAL,
                    success: false,
                    publish: None,
                }
            }
        },
        Err(kvs3_common::key::KeyError::BufferTooSmall(_)) => {
            obj_owned = match object_key_from_offload(&job.ns_id, &job.keys[idx]) {
                Ok(k) => k,
                Err(_) => {
                    return KeyResult {
                        idx,
                        code: FAIL_LOCAL,
                        success: false,
                        publish: None,
                    }
                }
            };
            &obj_owned
        }
        Err(_) => {
            return KeyResult {
                idx,
                code: FAIL_LOCAL,
                success: false,
                publish: None,
            }
        }
    };
    let mut attempt = 0u32;
    let mut success = false;
    let mut last_status = 0u16;
    let mut cancelled = false;
    let mut last_elapsed = 0.0f64;
    let mut refreshed = false;
    let mut current_s3 = s3;
    let mut forced_code: Option<u8> = None;
    let mut skip_http = false;
    // Safe multipart RDMA PUT only when the resolved mode is rdma and a NIXL
    // transport is active. Declined/failed attempts safely fall back to the
    // plain HTTP PUT loop below (the object key is never created by RDMA
    // except on CompleteMultipartUpload 200).
    let rdma_transport = if inner.rdma_put_enabled() {
        inner
            .rdma
            .read()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .clone()
    } else {
        None
    };
    if let Some(transport) = rdma_transport {
        let attempt_start = Instant::now();
        let action = try_rdma_put(
            &inner,
            &current_s3,
            &bucket,
            transport.as_ref(),
            &region,
            slot,
            obj_key,
            &headers,
            body.len(),
            job_deadline,
        )
        .await;
        last_elapsed = attempt_start.elapsed().as_secs_f64();
        match action {
            RdmaPutAction::Success => {
                success = true;
                skip_http = true;
                inner.metrics.add_rdma_put(body.len() as u64);
            }
            RdmaPutAction::Fallback => {}
            RdmaPutAction::Fail(code) => {
                forced_code = Some(code);
                skip_http = true;
            }
            RdmaPutAction::Cancelled => {
                cancelled = true;
                skip_http = true;
            }
        }
    }
    if !skip_http {
        loop {
            attempt += 1;
            let now_i = Instant::now();
            if now_i >= job_deadline {
                cancelled = true;
                break;
            }
            let attempt_start = Instant::now();
            let call_deadline = now_i
                + Duration::from_millis(inner.cfg.io.put_timeout_ms)
                    .min(job_deadline.saturating_duration_since(now_i));
            inner.metrics.add_put_attempt(body.len() as u64);
            let res = tokio::time::timeout_at(
                call_deadline.into(),
                current_s3.put(&bucket, obj_key, body, &headers),
            )
            .await;
            last_elapsed = attempt_start.elapsed().as_secs_f64();
            match res {
                Ok(Ok(r)) if r.status == 200 => {
                    success = true;
                    break;
                }
                Ok(Ok(r)) if (r.status == 401 || r.status == 403) && !refreshed && attempt < 3 => {
                    // C-2 residual: reload creds once and retry safe request.
                    refreshed = true;
                    crate::logging::log_raw(format!(
                        "kvs3-engine: PUT status {}; reloading credentials and retrying once",
                        r.status
                    ));
                    if refresh_s3_credentials(&inner).is_ok() {
                        if let Ok(s3b) = get_s3(&inner) {
                            current_s3 = s3b;
                            continue;
                        }
                    }
                    last_status = r.status;
                    break;
                }
                Ok(Ok(r)) => {
                    last_status = r.status;
                    if (r.status == 503 || r.status == 429)
                        && attempt <= 2
                        && Instant::now() < job_deadline
                    {
                        inner.note_put_congestion();
                        let backoff = if attempt == 1 { 100 } else { 300 };
                        tokio::time::sleep(Duration::from_millis(backoff)).await;
                        continue;
                    }
                    break;
                }
                Err(_) => {
                    if Instant::now() >= job_deadline {
                        cancelled = true;
                    }
                    last_status = 0;
                    break;
                }
                Ok(Err(kvs3_common::s3::StoreError::Timeout(_))) => {
                    if Instant::now() >= job_deadline {
                        cancelled = true;
                    }
                    last_status = 0;
                    break;
                }
                Ok(Err(_)) => {
                    last_status = 0;
                    break;
                }
            }
        }
    }
    drop(permit);
    if success {
        inner.metrics.add_put_bytes(body.len() as u64);
        inner.metrics.add_put_objects_for_durability(&durability, 1);
        note_put(&inner, FAIL_OK, 1, last_elapsed);
        KeyResult {
            idx,
            code: FAIL_OK,
            success: true,
            publish: Some(ObjMeta {
                key: key_id_final,
                len: inner.row_bytes as u32,
                pos: meta.pos,
                parent: meta.parent.as_str().to_string(),
                class: meta.class.as_str().to_string(),
                xxh3,
                durability,
                seg: String::new(),
                seg_off: 0,
                mac: String::new(),
            }),
        }
    } else {
        let code = if cancelled {
            FAIL_CANCELLED
        } else if let Some(code) = forced_code {
            code
        } else if (400..500).contains(&last_status) && last_status != 408 && last_status != 429 {
            inner.record_config_error(&format!("PUT status {last_status} for bucket {bucket}"));
            FAIL_CONFIG
        } else {
            FAIL_TRANSIENT
        };
        note_put(&inner, code, 1, last_elapsed);
        KeyResult {
            idx,
            code,
            success: false,
            publish: None,
        }
    }
}

struct UploadPhase {
    /// True when the S3 upload loop actually ran (slot region and S3 available).
    ran: bool,
    publish_slots: Vec<Option<ObjMeta>>,
    success_indices: Vec<usize>,
    /// First row index that failed / created a prefix hole.
    hole: Option<usize>,
}

/// Execute the S3 uploads for the selected key indices. Shared by sync and
/// advisory claim modes; updates outcomes/ok for every attempted/failed key.
async fn perform_uploads(
    inner: &Arc<EngineInner>,
    job: &Arc<PutJob>,
    kids: &[Option<String>],
    upload_indices: &[usize],
    outcomes: &mut [u8],
    ok: &mut [bool],
) -> UploadPhase {
    let n = outcomes.len();
    let mut phase = UploadPhase {
        ran: false,
        publish_slots: vec![None; n],
        success_indices: Vec::new(),
        hole: None,
    };
    if upload_indices.is_empty() {
        return phase;
    }
    let region = inner
        .slot_region
        .read()
        .unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        })
        .clone();
    let Some(region) = region else {
        for &i in upload_indices {
            outcomes[i] = FAIL_LOCAL;
        }
        return phase;
    };
    let s3 = match get_s3(inner) {
        Ok(s) => s,
        Err(e) => {
            for &i in upload_indices {
                inner.record_config_error(&format!("PUT s3 unavailable: {e}"));
                outcomes[i] = FAIL_CONFIG;
            }
            return phase;
        }
    };
    phase.ran = true;
    // Hoist invariants out of the per-key loop: MAC key derivation and slot
    // region are shared for the whole job.
    let mac_key = inner
        .control
        .lock()
        .unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        })
        .mac_key
        .as_deref()
        .map(kv_mac_key_from_secret);
    let durability_of: Vec<String> = job
        .meta
        .iter()
        .map(|m| {
            inner
                .cfg
                .write_policy
                .durability_for_class(m.class.as_str())
                .to_string()
        })
        .collect();
    let groups: Vec<Vec<usize>> = if segment_writes_enabled(inner) {
        group_upload_indices_by_durability(
            upload_indices,
            inner.cfg.io.segment_max_chunks,
            inner.cfg.io.segment_max_bytes,
            inner.row_bytes,
            &durability_of,
        )
    } else {
        upload_indices.iter().map(|&idx| vec![idx]).collect()
    };
    let make_task = |idx: usize| UploadTask {
        inner: inner.clone(),
        job: job.clone(),
        region: region.clone(),
        s3: s3.clone(),
        mac_key,
        key_id_final: final_key_id(job, kids, idx),
        idx,
        slot: job.slots.get(idx).copied().unwrap_or(-1),
    };
    let mut tasks: Vec<Option<UploadGroupTask>> = Vec::with_capacity(groups.len());
    let mut task_first: Vec<usize> = Vec::with_capacity(groups.len());
    for (seq, group) in groups.into_iter().enumerate() {
        let group_first = group[0];
        task_first.push(group_first);
        let task = if group.len() >= 2 {
            let members = group
                .iter()
                .map(|&idx| SegmentMember {
                    idx,
                    key_id_final: final_key_id(job, kids, idx),
                    slot: job.slots.get(idx).copied().unwrap_or(-1),
                })
                .collect();
            UploadGroupTask::Segment(SegmentTask {
                inner: inner.clone(),
                job: job.clone(),
                region: region.clone(),
                s3: s3.clone(),
                mac_key,
                durability: durability_of[group[0]].clone(),
                members,
                seq: seq as u32,
            })
        } else {
            UploadGroupTask::Single(make_task(group[0]))
        };
        tasks.push(Some(task));
    }
    let total = tasks.len();
    let window = total.min(inner.cfg.io.max_inflight_puts.max(2));
    let mut futs: FuturesUnordered<_> = FuturesUnordered::new();
    let mut next = 0usize;
    let blocked_by_hole = |next: usize, hole: Option<usize>| {
        hole.is_some_and(|h| next < total && task_first[next] > h)
    };
    while next < total && futs.len() < window && !blocked_by_hole(next, phase.hole) {
        let task = tasks[next].take().expect("upload task present");
        next += 1;
        futs.push(run_upload_group(task));
    }
    while let Some(results) = futs.next().await {
        for res in results {
            let idx = res.idx;
            outcomes[idx] = res.code;
            ok[idx] = res.success;
            if !res.success {
                // DP-14 prefix hole: stop launching rows after the first
                // failed upload (already-started rows finish and publish).
                phase.hole = Some(phase.hole.map_or(idx, |h| h.min(idx)));
            } else {
                if let Some(p) = res.publish {
                    if inner.cfg.write_policy.claim_mode == "sync" {
                        // DP-11: publish each row as soon as its upload
                        // succeeds; the background loop batches (32/50 ms in
                        // spirit, bounded by its queue/batch limits).
                        let ns_now = inner.current_ns_id();
                        if ns_now == job.ns_id {
                            inner.enqueue_publish_row(&job.ns_id, p);
                        } else {
                            inner.metrics.dropped_publish_stale_ns(1);
                            inner.metrics.add_put_orphan_bytes(p.len as u64);
                        }
                    } else {
                        phase.publish_slots[idx] = Some(p);
                    }
                }
                phase.success_indices.push(idx);
            }
        }
        if next < total && futs.len() < window && !blocked_by_hole(next, phase.hole) {
            let task = tasks[next].take().expect("upload task present");
            next += 1;
            futs.push(run_upload_group(task));
        }
    }
    phase
}

/// DP-11 estimate for tentative waiters: clamp(bytes / max(recent rate, 50
/// MB/s), 50, ttl_s*1000).
/// DP-14 claim TTL: clamp(D + 10, 60, 600) where D is the job deadline
/// duration in seconds (not the fixed put_timeout_ms).
fn claim_ttl_for(deadline: Instant, now: Instant) -> u64 {
    let d = deadline.saturating_duration_since(now).as_secs_f64().ceil() as u64;
    d.saturating_add(10).clamp(CLAIM_TTL_S, 600)
}

fn record_put_rate(inner: &EngineInner, bytes: u64, elapsed: Duration) {
    let s = elapsed.as_secs_f64();
    if bytes > 0 && s > 0.0 {
        inner.metrics.set_put_rate(bytes as f64 / s);
    }
}

fn push_put_samples(inner: &EngineInner, submitted: Instant, started: Instant) {
    // EN-14 object_seconds for PUT: sid 3 queue, sid 5 body (first_byte is
    // only emitted by the v2 read executor).
    inner.push_sample(
        3,
        started.saturating_duration_since(submitted).as_secs_f64(),
    );
    inner.push_sample(5, started.elapsed().as_secs_f64());
}

fn claim_est_ms(inner: &EngineInner, bytes: u64, ttl_s: u64) -> u64 {
    let rate = inner
        .budget
        .lock()
        .unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        })
        .write_grant
        .unwrap_or(inner.cfg.write_policy.static_rate_bytes_s as f64)
        .max(50_000_000.0);
    let ms = (bytes as f64 / rate * 1000.0).round() as u64;
    ms.clamp(50, ttl_s.saturating_mul(1000).max(50))
}

pub(crate) async fn run_put_job(inner: Arc<EngineInner>, job: PutJob) -> CompletionData {
    if inner.feat.write_partial_grant
        && inner.cfg.write_policy.enforce_write_budget
        && inner.row_bytes > 0
        && !job.keys.is_empty()
    {
        let ready = !inner.closed.load(std::sync::atomic::Ordering::Relaxed)
            && !inner.write_cancel_requested()
            && inner.is_write_ready();
        if ready {
            let n = job.keys.len();
            let row = inner.row_bytes;
            let k = inner
                .budget
                .lock()
                .unwrap_or_else(|p| {
                    kvs3_sync::lock::note_poison();
                    p.into_inner()
                })
                .take_rows(n, row, mono_now_ms());
            if k < n {
                let suffix_bytes = (n - k).saturating_mul(row) as u64;
                {
                    let mut p = inner.presence.write().unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    });
                    for key in &job.keys[k..] {
                        p.remove_pending_write_raw(key);
                    }
                }
                {
                    let mut b = inner.budget.lock().unwrap_or_else(|p| {
                        kvs3_sync::lock::note_poison();
                        p.into_inner()
                    });
                    b.inflight_write_bytes = b.inflight_write_bytes.saturating_sub(suffix_bytes);
                }
                if k == 0 {
                    inner.metrics.inc_write_budget_denied();
                    let mut codes = vec![FAIL_SKIPPED; n];
                    for (i, key) in job.keys.iter().enumerate() {
                        if key_id_string(key).is_none() {
                            codes[i] = FAIL_LOCAL;
                        }
                    }
                    let skipped = codes.iter().filter(|&&c| c == FAIL_SKIPPED).count() as u64;
                    let invalid = codes.iter().filter(|&&c| c == FAIL_LOCAL).count() as u64;
                    inner.metrics.write_rows("budget", skipped);
                    if invalid > 0 {
                        inner.metrics.write_rows("error", invalid);
                    }
                    log_store_truncated(job.job_id, n, 0, "budget");
                    return complete(
                        JobKind::Store,
                        job.job_id,
                        job.submitted,
                        Some(Instant::now()),
                        vec![false; n],
                        codes,
                        0,
                        false,
                        None,
                        0,
                    );
                }
                let job_id_for_log = job.job_id;
                let suffix_codes: Vec<u8> = job.keys[k..]
                    .iter()
                    .map(|key| {
                        if key_id_string(key).is_none() {
                            FAIL_LOCAL
                        } else {
                            FAIL_SKIPPED
                        }
                    })
                    .collect();
                let mut trunc = job;
                trunc.keys.truncate(k);
                trunc.slots.truncate(k);
                trunc.meta.truncate(k);
                let mut comp =
                    run_put_job_inner(inner.clone(), trunc, Some(k as u64 * row as u64)).await;
                let skipped = suffix_codes.iter().filter(|&&c| c == FAIL_SKIPPED).count() as u64;
                let invalid = suffix_codes.iter().filter(|&&c| c == FAIL_LOCAL).count() as u64;
                comp.ok.extend(std::iter::repeat_n(false, n - k));
                comp.failures.extend(suffix_codes);
                comp.outcome = classify(JobKind::Store, &comp.failures, false, None);
                inner.metrics.write_rows("budget", skipped);
                if invalid > 0 {
                    inner.metrics.write_rows("error", invalid);
                }
                log_store_truncated(
                    job_id_for_log,
                    n,
                    comp.ok.iter().filter(|&&b| b).count(),
                    "budget",
                );
                return comp;
            }
            return run_put_job_inner(inner, job, Some(n as u64 * row as u64)).await;
        }
    }
    run_put_job_inner(inner, job, None).await
}

pub(crate) async fn run_put_job_inner(
    inner: Arc<EngineInner>,
    job: PutJob,
    prepaid_budget: Option<u64>,
) -> CompletionData {
    let started = Instant::now();
    let job = Arc::new(job);
    let n = job.keys.len();
    let mut outcomes = vec![FAIL_SKIPPED; n];
    let mut ok = vec![false; n];
    let start = job.submitted;
    let job_deadline = job.deadline;
    let job_bytes = (n as u64).saturating_mul(inner.row_bytes as u64);
    let mut write_guard = Some(WriteBytesGuard {
        inner: inner.clone(),
        bytes: job_bytes,
    });
    // C033: tokens prepaid by take_rows must already be owned by a Drop-safe
    // guard before the early closed/draining return below.
    let mut budget_guard: Option<WriteBudgetGuard> = if inner.cfg.write_policy.enforce_write_budget
    {
        prepaid_budget.map(|prepaid| WriteBudgetGuard::new(inner.clone(), prepaid.min(job_bytes)))
    } else {
        None
    };
    let kids: Vec<Option<String>> = job.keys.iter().map(|k| key_id_string(k)).collect();
    let ns_id = job.ns_id.clone();
    let claim_ttl_s = claim_ttl_for(job_deadline, Instant::now());
    let valid_indices: Vec<usize> = kids
        .iter()
        .enumerate()
        .filter_map(|(i, k)| if k.is_some() { Some(i) } else { None })
        .collect();
    let key_ids: Vec<String> = valid_indices
        .iter()
        .filter_map(|&i| kids[i].clone())
        .collect();

    // R2-37: fail fast before claiming/reading slots when writes are not ready.
    let early = if inner.closed.load(std::sync::atomic::Ordering::Relaxed)
        || inner.write_cancel_requested()
    {
        Some(FAIL_CANCELLED)
    } else if prepaid_budget.is_none() && !inner.is_write_ready() {
        Some(FAIL_SKIPPED)
    } else {
        None
    };
    if let Some(code) = early {
        // Any granted claims are not possible yet; cleanup pending accounting.
        let mut out = vec![code; n];
        for (i, kid) in kids.iter().enumerate() {
            if kid.is_none() {
                out[i] = FAIL_LOCAL;
            }
        }
        note_result_codes(&inner, &out, start.elapsed().as_secs_f64());
        remove_pending(&inner, &job.keys);
        drop(write_guard.take());
        let comp = complete(
            JobKind::Store,
            job.job_id,
            start,
            Some(started),
            vec![false; n],
            out,
            0,
            false,
            None,
            0,
        );

        return comp;
    }

    // W1: enforce the writer token budget before claiming or uploading when
    // enabled. A denied job skips (FAIL_SKIPPED; invalid keys stay FAIL_LOCAL)
    // without touching the write breaker. The guard refunds every reserved
    // token not consumed by successfully written objects on any exit path.
    if inner.cfg.write_policy.enforce_write_budget && budget_guard.is_none() {
        if !inner.try_take_write_bytes(job_bytes) {
            let mut out = vec![FAIL_SKIPPED; n];
            for (i, kid) in kids.iter().enumerate() {
                if kid.is_none() {
                    out[i] = FAIL_LOCAL;
                }
            }
            inner.metrics.inc_write_budget_denied();
            inner.metrics.write_rows(
                "budget",
                out.iter().filter(|&&c| c == FAIL_SKIPPED).count() as u64,
            );
            remove_pending(&inner, &job.keys);
            drop(write_guard.take());
            let comp = complete(
                JobKind::Store,
                job.job_id,
                start,
                Some(started),
                vec![false; n],
                out,
                0,
                false,
                None,
                0,
            );
            return comp;
        } else {
            budget_guard = Some(WriteBudgetGuard::new(inner.clone(), job_bytes));
        }
    }

    // W3: advisory claim mode starts the claim RPC (if kvcat is available)
    // concurrently with the upload path and reconciles afterwards. DP-14
    // partial-grant writes must use the sync claim/retry path instead so a
    // transient >1 s claim cannot discard an uploaded prefix.
    if inner.cfg.write_policy.claim_mode == "advisory" && !inner.feat.write_partial_grant {
        let est_ms = claim_est_ms(&inner, job_bytes, claim_ttl_s);
        let trace = kvs3_common::obs::trace_header(
            &kvs3_common::key::inst16(&inner.cfg.instance_id),
            job.job_id,
        );
        let claim_task = get_kvcat(&inner).ok().map(|kvcat| {
            let ns = ns_id.clone();
            let owner = inner.cfg.instance_id.clone();
            let boot_id = inner.boot_id.clone();
            let keys = key_ids.clone();
            let trace = trace.clone();
            let deadline = job_deadline;
            tokio::spawn(async move {
                let claim_wait = deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(1000));
                if claim_wait.is_zero() {
                    return None;
                }
                match tokio::time::timeout(
                    claim_wait,
                    kvcat.claim_with_trace(
                        &ns,
                        &owner,
                        &boot_id,
                        est_ms,
                        claim_ttl_s,
                        &keys,
                        Some(&trace),
                    ),
                )
                .await
                {
                    Ok(Ok(res)) if res.len() == keys.len() => Some(res),
                    _ => None,
                }
            })
        });

        // Candidate selection uses local presence dedup (allow_unclaimed
        // semantics) so uploads can start without waiting for the claim RPC.
        let mut upload_indices: Vec<usize> = Vec::new();
        for i in 0..n {
            if kids[i].is_none() {
                outcomes[i] = FAIL_LOCAL;
                continue;
            }
            let present = inner
                .presence
                .read()
                .unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                })
                .maybe_present_raw(&job.keys[i], mono_now_ms());
            if present {
                outcomes[i] = FAIL_SKIPPED;
                ok[i] = true;
                inner.metrics.write_rows("exists", 1);
                continue;
            }
            upload_indices.push(i);
        }
        let phase =
            perform_uploads(&inner, &job, &kids, &upload_indices, &mut outcomes, &mut ok).await;
        let claimed_res: Option<Vec<ClaimStatus>> = match claim_task {
            Some(handle) => handle.await.ok().flatten(),
            None => None,
        };
        let mut uploaded_success = vec![false; n];
        for &i in &phase.success_indices {
            uploaded_success[i] = true;
        }
        let mut final_publish: Vec<ObjMeta> = Vec::new();
        let mut final_success_indices: Vec<usize> = Vec::new();
        let release_keys: Vec<String>;
        let mut advisory_unclaimed = 0u64;
        match claimed_res {
            None => {
                advisory_unclaimed = key_ids.len() as u64;
                if inner.cfg.write_policy.allow_unclaimed_writes {
                    // No claim: keep local-dedup upload and publish results.
                    for &i in &phase.success_indices {
                        final_success_indices.push(i);
                        if let Some(p) = phase.publish_slots[i].clone() {
                            final_publish.push(p);
                        }
                    }
                    release_keys = Vec::new();
                } else {
                    // Claim unavailable/failed: abort the job. Discard uploaded
                    // results (no publish/own_writes/bytes) and release every
                    // valid key id as a best-effort R2-08 safeguard.
                    for i in 0..n {
                        if kids[i].is_none() {
                            outcomes[i] = FAIL_LOCAL;
                        } else {
                            outcomes[i] = FAIL_SKIPPED;
                        }
                        ok[i] = false;
                    }
                    final_publish.clear();
                    final_success_indices.clear();
                    release_keys = key_ids.clone();
                }
            }
            Some(res) => {
                let mut claimed_by_idx: Vec<Option<ClaimStatus>> = vec![None; n];
                for (pos, &i) in valid_indices.iter().enumerate() {
                    claimed_by_idx[i] = Some(res[pos]);
                }
                let mut releases: Vec<String> = Vec::new();
                for i in 0..n {
                    if kids[i].is_none() {
                        outcomes[i] = FAIL_LOCAL;
                        ok[i] = false;
                        continue;
                    }
                    let meta = &job.meta[i];
                    let key_id_final = if meta.key.is_empty() {
                        kids[i].clone().unwrap_or_default()
                    } else {
                        meta.key.as_str().to_string()
                    };
                    match claimed_by_idx[i] {
                        Some(ClaimStatus::Granted) => {
                            if uploaded_success[i] {
                                outcomes[i] = FAIL_OK;
                                ok[i] = true;
                                final_success_indices.push(i);
                                if let Some(p) = phase.publish_slots[i].clone() {
                                    final_publish.push(p);
                                }
                            } else {
                                // Granted but not successfully written (local
                                // skip or upload failure): release the claim.
                                releases.push(key_id_final);
                            }
                        }
                        Some(ClaimStatus::Exists) => {
                            outcomes[i] = FAIL_SKIPPED;
                            ok[i] = true;
                            inner.metrics.write_rows("exists", 1);
                        }
                        Some(ClaimStatus::Busy)
                        | Some(ClaimStatus::Tombstoned)
                        | Some(ClaimStatus::Unknown)
                        | None => {
                            outcomes[i] = FAIL_SKIPPED;
                            ok[i] = false;
                            inner.metrics.write_rows("busy", 1);
                        }
                    }
                }
                release_keys = releases;
            }
        }
        let retained_indices: HashSet<usize> = final_success_indices.iter().copied().collect();
        let mut discarded_uploads: Vec<ObjMeta> = Vec::new();
        for &i in &phase.success_indices {
            if !retained_indices.contains(&i) {
                if let Some(p) = phase.publish_slots[i].clone() {
                    discarded_uploads.push(p);
                }
            }
        }
        if !discarded_uploads.is_empty() {
            cleanup_discarded_uploads(&inner, &discarded_uploads, &final_publish).await;
        }
        let written_count = final_success_indices.len() as u64;
        let bytes = written_count * inner.row_bytes as u64;
        if advisory_unclaimed > 0 {
            inner.metrics.write_rows("unclaimed", advisory_unclaimed);
            if written_count == 0 {
                log_store_truncated(job.job_id, n, 0, "unclaimed");
            }
        }
        record_put_rate(&inner, bytes, started.elapsed());
        push_put_samples(&inner, job.submitted, started);
        {
            let mut p = inner.presence.write().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            for idx in &final_success_indices {
                p.add_own_write_raw(&job.keys[*idx]);
            }
            for key in &job.keys {
                p.remove_pending_write_raw(key);
            }
        }
        let comp = complete(
            JobKind::Store,
            job.job_id,
            start,
            Some(started),
            ok,
            outcomes,
            bytes,
            false,
            None,
            0,
        );
        push_put_samples(&inner, job.submitted, started);
        drop(write_guard.take());
        if let Some(g) = budget_guard.as_mut() {
            g.settle(bytes);
        }
        if !final_publish.is_empty() {
            let ns_now = inner.current_ns_id();
            if ns_now != ns_id {
                crate::logging::log_raw(format!(
                    "kvs3-engine: dropping {} publish(es) from stale epoch ns",
                    final_publish.len()
                ));
                inner
                    .metrics
                    .dropped_publish_stale_ns(final_publish.len() as u64);
                let dropped_bytes: u64 = final_publish.iter().map(|p| p.len as u64).sum();
                if dropped_bytes > 0 {
                    inner.metrics.add_put_orphan_bytes(dropped_bytes);
                }
            } else {
                inner.enqueue_publishes(&ns_id, final_publish);
            }
        }
        if !release_keys.is_empty() {
            inner.enqueue_releases(&ns_id, release_keys);
            inner.notify_publish.notify_one();
        }
        return comp;
    }

    let mut claimed: Option<Vec<ClaimStatus>> = None;
    let mut claim_failed = false;
    let est_ms = claim_est_ms(&inner, job_bytes, claim_ttl_s);
    if let Ok(kvcat) = get_kvcat(&inner) {
        // Claim retry once per DP-14 (1 s then 2 s cap). Connect/4xx are fatal;
        // 503 Overloaded honors Retry-After (clamped 200..2000 ms, jittered).
        let mut pause_ms = 200u64;
        for (limit_ms, can_retry) in [(1_000u64, true), (2_000u64, false)] {
            let now = Instant::now();
            let left = job_deadline.saturating_duration_since(now);
            if left.is_zero() {
                break;
            }
            let wait = left.min(Duration::from_millis(limit_ms));
            let mut fatal = false;
            match tokio::time::timeout(
                wait,
                kvcat.claim_with_trace(
                    &ns_id,
                    &inner.cfg.instance_id,
                    &inner.boot_id,
                    est_ms,
                    claim_ttl_s,
                    &key_ids,
                    Some(&kvs3_common::obs::trace_header(
                        &kvs3_common::key::inst16(&inner.cfg.instance_id),
                        job.job_id,
                    )),
                ),
            )
            .await
            {
                Ok(Ok(res)) if res.len() == key_ids.len() => {
                    claimed = Some(res);
                    claim_failed = false;
                    break;
                }
                Ok(Err(e)) => {
                    claim_failed = true;
                    match &e {
                        KvcatError::Overloaded { after_ms } => {
                            if can_retry {
                                if let Some(ms) = after_ms {
                                    pause_ms = (*ms).clamp(200, 2_000);
                                }
                            }
                        }
                        e if e.is_fatal() => fatal = true,
                        _ => {}
                    }
                }
                Ok(Ok(_)) => claim_failed = true,
                Err(_) => claim_failed = true,
            }
            if fatal {
                break;
            }
            if can_retry {
                inner.metrics.inc_claim_retries();
                let jitter = (mono_now_ms() % 41) as i64 - 20;
                let ms = ((pause_ms as i64) * (100 + jitter) / 100).max(1) as u64;
                let left2 = job_deadline.saturating_duration_since(Instant::now());
                let sleep_ms = ms.min(left2.as_millis() as u64).max(1);
                tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
            }
        }
        if let Some(res) = claimed.as_ref() {
            if res.len() == key_ids.len() {
                claim_failed = false;
            }
        }
    } else {
        claim_failed = true;
    }
    if claim_failed && !inner.cfg.write_policy.allow_unclaimed_writes {
        for (i, kid) in kids.iter().enumerate() {
            if kid.is_none() {
                outcomes[i] = FAIL_LOCAL;
            } else {
                outcomes[i] = FAIL_SKIPPED;
            }
        }
        note_result_codes(&inner, &outcomes, start.elapsed().as_secs_f64());
        if !key_ids.is_empty() {
            inner.metrics.write_rows("unclaimed", key_ids.len() as u64);
        }
        log_store_truncated(job.job_id, n, 0, "unclaimed");
        remove_pending(&inner, &job.keys);
        drop(write_guard.take());
        let comp = complete(
            JobKind::Store,
            job.job_id,
            start,
            Some(started),
            ok,
            outcomes,
            0,
            false,
            None,
            0,
        );

        // Best-effort async release: a timed-out/length-mismatched claim may
        // still have granted keys on kvcat (R2-08).
        if !key_ids.is_empty() {
            inner.enqueue_releases(&ns_id, key_ids.clone());
            inner.notify_publish.notify_one();
        }
        return comp;
    }

    let mut claimed_by_idx: Vec<Option<ClaimStatus>> = vec![None; n];
    if let Some(res) = claimed.as_ref() {
        for (pos, &i) in valid_indices.iter().enumerate() {
            claimed_by_idx[i] = Some(res[pos]);
        }
    }
    let claim_ok = claimed.is_some();

    // Per-key claim matching runs first so a granted claim is always tracked
    // for release regardless of later cancellation/timeout/failure paths.
    let mut release_ids: Vec<Option<String>> = vec![None; n];
    let mut upload_indices: Vec<usize> = Vec::new();
    let mut claim_hole: Option<usize> = None;
    for i in 0..n {
        let Some(kid) = kids[i].clone() else {
            outcomes[i] = FAIL_LOCAL;
            claim_hole.get_or_insert(i);
            continue;
        };
        let meta = &job.meta[i];
        let key_id_final = if meta.key.is_empty() {
            kid.clone()
        } else {
            meta.key.as_str().to_string()
        };
        if claim_hole.is_some() {
            // DP-14 prefix hole: rows after the hole are not uploaded, but a
            // granted claim for them must still be released.
            if claim_ok && matches!(claimed_by_idx[i], Some(ClaimStatus::Granted)) {
                release_ids[i] = Some(key_id_final);
                // Preserve the local failure for a missing slot region even
                // though this row is not uploaded due to the prefix hole.
                let no_region = inner
                    .slot_region
                    .read()
                    .map(|r| r.is_none())
                    .unwrap_or(true);
                outcomes[i] = if no_region { FAIL_LOCAL } else { FAIL_SKIPPED };
            } else {
                outcomes[i] = FAIL_SKIPPED;
            }
            continue;
        }
        if claim_ok {
            match claimed_by_idx[i] {
                Some(ClaimStatus::Exists) => {
                    outcomes[i] = FAIL_SKIPPED;
                    ok[i] = true;
                    inner.metrics.write_rows("exists", 1);
                    continue;
                }
                Some(ClaimStatus::Busy) => {
                    // R2-11: busy is a skip, not a hole (another writer owns it).
                    outcomes[i] = FAIL_SKIPPED;
                    inner.metrics.write_rows("busy", 1);
                    continue;
                }
                Some(ClaimStatus::Tombstoned) | Some(ClaimStatus::Unknown) | None => {
                    // R2-11: tombstoned/unknown creates a prefix hole.
                    outcomes[i] = FAIL_SKIPPED;
                    inner.metrics.write_rows("busy", 1);
                    claim_hole = Some(i);
                    continue;
                }
                Some(ClaimStatus::Granted) => {
                    release_ids[i] = Some(key_id_final);
                }
            }
        } else {
            // allow_unclaimed_writes: local dedup only.
            let present = inner
                .presence
                .read()
                .unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                })
                .maybe_present_raw(&job.keys[i], mono_now_ms());
            if present {
                outcomes[i] = FAIL_SKIPPED;
                ok[i] = true;
                inner.metrics.write_rows("exists", 1);
                continue;
            }
        }
        upload_indices.push(i);
    }
    if !claim_ok && !key_ids.is_empty() {
        inner.metrics.write_rows("unclaimed", key_ids.len() as u64);
    }

    let phase = perform_uploads(&inner, &job, &kids, &upload_indices, &mut outcomes, &mut ok).await;
    if phase.ran {
        let mut publish_slots = phase.publish_slots;
        let success_indices = phase.success_indices;
        for idx in &success_indices {
            release_ids[*idx] = None;
        }
        let published: Vec<ObjMeta> = publish_slots.drain(..).flatten().collect();
        // Batch one presence write lock for own-write insertion and
        // pending-write cleanup before completing the job.
        {
            let mut p = inner.presence.write().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            for idx in &success_indices {
                p.add_own_write_raw(&job.keys[*idx]);
            }
            for key in &job.keys {
                p.remove_pending_write_raw(key);
            }
        }
        let written_count = success_indices.len() as u64;
        let bytes = written_count * inner.row_bytes as u64;
        record_put_rate(&inner, bytes, started.elapsed());
        push_put_samples(&inner, job.submitted, started);
        if let Some(h) = phase.hole.or(claim_hole) {
            let _ = h;
            log_store_truncated(job.job_id, n, written_count as usize, "hole");
        }
        let release_keys: Vec<String> = release_ids.into_iter().flatten().collect();
        let comp = complete(
            JobKind::Store,
            job.job_id,
            start,
            Some(started),
            ok,
            outcomes,
            bytes,
            false,
            None,
            0,
        );
        drop(write_guard.take());
        if let Some(g) = budget_guard.as_mut() {
            g.settle(bytes);
        }
        // EF-12: completion is reported first; publish/release are async
        // and retried via bounded pending queues.
        if !published.is_empty() {
            let ns_now = inner.current_ns_id();
            if ns_now != ns_id {
                crate::logging::log_raw(format!(
                    "kvs3-engine: dropping {} publish(es) from stale epoch ns",
                    published.len()
                ));
                inner
                    .metrics
                    .dropped_publish_stale_ns(published.len() as u64);
                let dropped_bytes: u64 = published.iter().map(|p| p.len as u64).sum();
                if dropped_bytes > 0 {
                    inner.metrics.add_put_orphan_bytes(dropped_bytes);
                }
            } else {
                inner.enqueue_publishes(&ns_id, published);
            }
        }
        if !release_keys.is_empty() {
            inner.enqueue_releases(&ns_id, release_keys);
            inner.notify_publish.notify_one();
        }
        return comp;
    }

    remove_pending(&inner, &job.keys);
    let release_keys: Vec<String> = release_ids.into_iter().flatten().collect();
    note_result_codes(&inner, &outcomes, start.elapsed().as_secs_f64());
    // No upload path reached the success branch, so no bytes were written by
    // this job (exists/dedup keys count as ok but transfer 0 bytes).
    let comp = complete(
        JobKind::Store,
        job.job_id,
        start,
        Some(started),
        ok,
        outcomes,
        0,
        false,
        None,
        0,
    );
    push_put_samples(&inner, job.submitted, started);
    if claim_hole.is_some() {
        log_store_truncated(job.job_id, n, 0, "hole");
    }
    drop(write_guard.take());
    if !release_keys.is_empty() {
        inner.enqueue_releases(&ns_id, release_keys);
        inner.notify_publish.notify_one();
    }
    comp
}
