use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::stream::{FuturesUnordered, StreamExt};
use kvs3_common::key::{object_key_from_offload, object_key_from_offload_into};
use kvs3_common::proto::ObjMeta;
use kvs3_common::s3::ObjectStore;
use kvs3_common::xxh3::{kv_mac_hex_with_key, kv_mac_key_from_secret, xxh3_hex};

use crate::kvcat_client::ClaimStatus;
use crate::{
    get_kvcat, get_s3, key_id_string, mono_finished_at, mono_now_ms, refresh_s3_credentials,
    CompletionData, EngineInner, PutJob, CLAIM_TTL_S, FAIL_CANCELLED, FAIL_CONFIG, FAIL_LOCAL,
    FAIL_OK, FAIL_SKIPPED, FAIL_TRANSIENT,
};

struct WriteBytesGuard {
    inner: Arc<EngineInner>,
    bytes: u64,
}

impl Drop for WriteBytesGuard {
    fn drop(&mut self) {
        let mut b = self.inner.budget.lock().unwrap();
        b.inflight_write_bytes = b.inflight_write_bytes.saturating_sub(self.bytes);
    }
}

fn remove_pending(inner: &Arc<EngineInner>, kids: &[Option<String>]) {
    let mut p = inner.presence.write().unwrap();
    for kid in kids.iter().flatten() {
        p.remove_pending_write(kid);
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
        || inner.draining.load(std::sync::atomic::Ordering::Relaxed)
        || Instant::now() >= job_deadline
    {
        let now_s = mono_now_ms() as f64 / 1000.0;
        inner.write_breaker.lock().unwrap().record_error(now_s, 0.0);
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
            return KeyResult {
                idx,
                code: FAIL_LOCAL,
                success: false,
                publish: None,
            }
        }
    };
    let permit = match tokio::time::timeout_at(job_deadline.into(), inner.put_sem.acquire()).await {
        Ok(Ok(p)) => p,
        _ => {
            let now_s = mono_now_ms() as f64 / 1000.0;
            inner.write_breaker.lock().unwrap().record_error(now_s, 0.0);
            return KeyResult {
                idx,
                code: if Instant::now() >= job_deadline {
                    FAIL_CANCELLED
                } else {
                    FAIL_TRANSIENT
                },
                success: false,
                publish: None,
            };
        }
    };
    let meta = &job.meta[idx];
    let xxh3 = xxh3_hex(body);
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
        let res = tokio::time::timeout_at(
            call_deadline.into(),
            current_s3.put(&inner.cfg.bucket, obj_key, body, &headers),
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
                eprintln!(
                    "kvs3-engine: PUT status {}; reloading credentials and retrying once",
                    r.status
                );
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
                if r.status == 503 && attempt <= 2 && Instant::now() < job_deadline {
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
    let now_s = mono_now_ms() as f64 / 1000.0;
    if success {
        inner.metrics.add_put_bytes(body.len() as u64);
        inner
            .write_breaker
            .lock()
            .unwrap()
            .record_success(now_s, last_elapsed);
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
            }),
        }
    } else {
        let code = if cancelled {
            FAIL_CANCELLED
        } else if (400..500).contains(&last_status) && last_status != 408 && last_status != 429 {
            inner.record_config_error(&format!(
                "PUT status {last_status} for bucket {}",
                inner.cfg.bucket
            ));
            FAIL_CONFIG
        } else {
            FAIL_TRANSIENT
        };
        inner
            .write_breaker
            .lock()
            .unwrap()
            .record_error(now_s, last_elapsed);
        KeyResult {
            idx,
            code,
            success: false,
            publish: None,
        }
    }
}

pub(crate) async fn run_put_job(inner: Arc<EngineInner>, job: PutJob) -> CompletionData {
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
    let kids: Vec<Option<String>> = job.keys.iter().map(|k| key_id_string(k)).collect();
    let ns_id = job.ns_id.clone();
    let claim_ttl_s = CLAIM_TTL_S.max(inner.cfg.io.put_timeout_ms / 1000 + 10);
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
        || inner.draining.load(std::sync::atomic::Ordering::Relaxed)
    {
        Some(FAIL_CANCELLED)
    } else if !inner.is_write_ready() {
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
        if code == FAIL_CANCELLED {
            let now_s = mono_now_ms() as f64 / 1000.0;
            inner
                .write_breaker
                .lock()
                .unwrap()
                .record_error(now_s, start.elapsed().as_secs_f64());
        }
        remove_pending(&inner, &kids);
        drop(write_guard.take());
        let comp = CompletionData {
            job_id: job.job_id,
            ok: vec![false; n],
            failures: out,
            bytes: 0,
            seconds: start.elapsed().as_secs_f64(),
            finished_at: mono_finished_at(),
            release_token: 0,
        };

        return comp;
    }

    let mut claimed: Option<Vec<ClaimStatus>> = None;
    let mut claim_failed = false;
    if let Ok(kvcat) = get_kvcat(&inner) {
        let claim_wait = job_deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(1000));
        if claim_wait.is_zero() {
            claim_failed = true;
        } else {
            match tokio::time::timeout(
                claim_wait,
                kvcat.claim(&ns_id, &inner.cfg.instance_id, claim_ttl_s, &key_ids),
            )
            .await
            {
                Ok(Ok(res)) if res.len() == key_ids.len() => claimed = Some(res),
                _ => claim_failed = true,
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
        remove_pending(&inner, &kids);
        drop(write_guard.take());
        let comp = CompletionData {
            job_id: job.job_id,
            ok,
            failures: outcomes,
            bytes: 0,
            seconds: start.elapsed().as_secs_f64(),
            finished_at: mono_finished_at(),
            release_token: 0,
        };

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
    for i in 0..n {
        let Some(kid) = kids[i].clone() else {
            outcomes[i] = FAIL_LOCAL;
            continue;
        };
        let meta = &job.meta[i];
        let key_id_final = if meta.key.is_empty() {
            kid.clone()
        } else {
            meta.key.as_str().to_string()
        };
        if claim_ok {
            match claimed_by_idx[i] {
                Some(ClaimStatus::Exists) => {
                    outcomes[i] = FAIL_OK;
                    ok[i] = true;
                    continue;
                }
                Some(ClaimStatus::Busy)
                | Some(ClaimStatus::Tombstoned)
                | Some(ClaimStatus::Unknown) => {
                    // R2-11: busy/tombstoned is a skip, not a layer failure.
                    outcomes[i] = FAIL_SKIPPED;
                    continue;
                }
                Some(ClaimStatus::Granted) => {
                    release_ids[i] = Some(key_id_final);
                }
                None => {
                    outcomes[i] = FAIL_SKIPPED;
                    continue;
                }
            }
        } else {
            // allow_unclaimed_writes: local dedup only.
            let present = inner
                .presence
                .read()
                .unwrap()
                .maybe_present(&kid, mono_now_ms());
            if present {
                outcomes[i] = FAIL_OK;
                ok[i] = true;
                continue;
            }
        }
        upload_indices.push(i);
    }

    if !upload_indices.is_empty() {
        let region = inner.slot_region.read().unwrap().clone();
        if region.is_none() {
            for &i in &upload_indices {
                outcomes[i] = FAIL_LOCAL;
            }
            upload_indices.clear();
        }
        let s3 = if upload_indices.is_empty() {
            None
        } else {
            match get_s3(&inner) {
                Ok(s) => Some(s),
                Err(e) => {
                    for &i in &upload_indices {
                        inner.record_config_error(&format!("PUT s3 unavailable: {e}"));
                        outcomes[i] = FAIL_CONFIG;
                    }
                    None
                }
            }
        };
        if let Some(s3) = s3 {
            if let Some(region) = region {
                if !upload_indices.is_empty() {
                    // Hoist invariants out of the per-key loop: MAC key derivation
                    // and slot region are shared for the whole job.
                    let mac_key = inner
                        .control
                        .lock()
                        .unwrap()
                        .mac_key
                        .as_deref()
                        .map(kv_mac_key_from_secret);
                    let window = upload_indices
                        .len()
                        .min(inner.cfg.io.max_inflight_puts.max(2));
                    let mut futs: FuturesUnordered<_> = FuturesUnordered::new();
                    let mut next = 0usize;
                    let total = upload_indices.len();
                    while next < total && futs.len() < window {
                        let idx = upload_indices[next];
                        next += 1;
                        let task = UploadTask {
                            inner: inner.clone(),
                            job: job.clone(),
                            region: region.clone(),
                            s3: s3.clone(),
                            mac_key,
                            key_id_final: if job.meta[idx].key.is_empty() {
                                kids[idx].clone().unwrap_or_default()
                            } else {
                                job.meta[idx].key.as_str().to_string()
                            },
                            idx,
                            slot: job.slots.get(idx).copied().unwrap_or(-1),
                        };
                        futs.push(upload_one(task));
                    }
                    let mut publish_slots: Vec<Option<ObjMeta>> = vec![None; n];
                    let mut success_ids: Vec<String> = Vec::new();
                    while let Some(res) = futs.next().await {
                        let idx = res.idx;
                        outcomes[idx] = res.code;
                        ok[idx] = res.success;
                        if res.success {
                            if let Some(p) = res.publish {
                                publish_slots[idx] = Some(p);
                            }
                            if let Some(kid) = &kids[idx] {
                                success_ids.push(kid.clone());
                            }
                            release_ids[idx] = None;
                        }
                        if next < total && futs.len() < window {
                            let idx = upload_indices[next];
                            next += 1;
                            let task = UploadTask {
                                inner: inner.clone(),
                                job: job.clone(),
                                region: region.clone(),
                                s3: s3.clone(),
                                mac_key,
                                key_id_final: if job.meta[idx].key.is_empty() {
                                    kids[idx].clone().unwrap_or_default()
                                } else {
                                    job.meta[idx].key.as_str().to_string()
                                },
                                idx,
                                slot: job.slots.get(idx).copied().unwrap_or(-1),
                            };
                            futs.push(upload_one(task));
                        }
                    }
                    let published: Vec<ObjMeta> = publish_slots.into_iter().flatten().collect();
                    // Batch one presence write lock for own-write insertion and
                    // pending-write cleanup before completing the job.
                    {
                        let mut p = inner.presence.write().unwrap();
                        for kid in &success_ids {
                            p.add_own_write(kid);
                        }
                        for kid in kids.iter().flatten() {
                            p.remove_pending_write(kid);
                        }
                    }
                    let written_count = success_ids.len() as u64;
                    let release_keys: Vec<String> = release_ids.into_iter().flatten().collect();
                    let comp = CompletionData {
                        job_id: job.job_id,
                        ok,
                        failures: outcomes,
                        bytes: written_count * inner.row_bytes as u64,
                        seconds: start.elapsed().as_secs_f64(),
                        finished_at: mono_finished_at(),
                        release_token: 0,
                    };
                    drop(write_guard.take());
                    // EF-12: completion is reported first; publish/release are async
                    // and retried via bounded pending queues.
                    if !published.is_empty() {
                        let ns_now = inner.current_ns_id();
                        if ns_now != ns_id {
                            eprintln!(
                                "kvs3-engine: dropping {} publish(es) from stale epoch ns",
                                published.len()
                            );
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
            }
        }
    }

    remove_pending(&inner, &kids);
    let release_keys: Vec<String> = release_ids.into_iter().flatten().collect();
    // No upload path reached the success branch, so no bytes were written by
    // this job (exists/dedup keys count as ok but transfer 0 bytes).
    let comp = CompletionData {
        job_id: job.job_id,
        ok,
        failures: outcomes,
        bytes: 0,
        seconds: start.elapsed().as_secs_f64(),
        finished_at: mono_finished_at(),
        release_token: 0,
    };
    drop(write_guard.take());
    if !release_keys.is_empty() {
        inner.enqueue_releases(&ns_id, release_keys);
        inner.notify_publish.notify_one();
    }
    comp
}
