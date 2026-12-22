use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kvs3_common::key::object_key_from_offload;
use kvs3_common::proto::ObjMeta;
use kvs3_common::s3::ObjectStore;
use kvs3_common::xxh3::{kv_mac_hex, xxh3_hex};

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

pub(crate) async fn run_put_job(inner: Arc<EngineInner>, job: PutJob) -> CompletionData {
    let n = job.keys.len();
    let mut outcomes = vec![FAIL_SKIPPED; n];
    let mut ok = vec![false; n];
    let mut written = vec![false; n];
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

    let mut claimed: Option<Vec<String>> = None;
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

    let mut claimed_by_idx: Vec<Option<String>> = vec![None; n];
    if let Some(res) = claimed.as_ref() {
        for (pos, &i) in valid_indices.iter().enumerate() {
            claimed_by_idx[i] = Some(res[pos].clone());
        }
    }
    let claim_ok = claimed.is_some();

    let mut publish_objs: Vec<ObjMeta> = Vec::new();
    let mut release_keys: Vec<String> = Vec::new();
    for i in 0..n {
        let Some(kid) = kids[i].clone() else {
            outcomes[i] = FAIL_LOCAL;
            continue;
        };
        let meta = &job.meta[i];
        let key_id_final = if meta.key.is_empty() {
            kid.clone()
        } else {
            meta.key.clone()
        };

        // Claim result matching comes BEFORE cancel/deadline checks so a
        // granted claim is always tracked for release (R2-08).
        if claim_ok {
            match claimed_by_idx[i].as_deref() {
                Some("exists") => {
                    outcomes[i] = FAIL_OK;
                    ok[i] = true;
                    continue;
                }
                Some("busy") | Some("tombstoned") => {
                    // R2-11: busy/tombstoned is a skip, not a layer failure.
                    outcomes[i] = FAIL_SKIPPED;
                    continue;
                }
                Some("granted") => {
                    release_keys.push(key_id_final.clone());
                }
                _ => {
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

        if inner.closed.load(std::sync::atomic::Ordering::Relaxed)
            || inner.draining.load(std::sync::atomic::Ordering::Relaxed)
            || Instant::now() >= job_deadline
        {
            let now_s = mono_now_ms() as f64 / 1000.0;
            inner
                .write_breaker
                .lock()
                .unwrap()
                .record_error(now_s, start.elapsed().as_secs_f64());
            outcomes[i] = FAIL_CANCELLED;
            continue;
        }
        if !inner.is_write_ready() {
            // R2-37: per-key write-not-ready fast fail.
            outcomes[i] = FAIL_SKIPPED;
            continue;
        }
        let slot = job.slots.get(i).copied().unwrap_or(-1);
        let region = match inner.slot_region.read().unwrap().clone() {
            Some(r) => r,
            None => {
                outcomes[i] = FAIL_LOCAL;
                continue;
            }
        };
        if region.slot_slice(slot).is_err() {
            outcomes[i] = FAIL_LOCAL;
            continue;
        }
        let permit =
            match tokio::time::timeout_at(job_deadline.into(), inner.put_sem.acquire()).await {
                Ok(Ok(p)) => p,
                _ => {
                    let now_s = mono_now_ms() as f64 / 1000.0;
                    inner
                        .write_breaker
                        .lock()
                        .unwrap()
                        .record_error(now_s, start.elapsed().as_secs_f64());
                    outcomes[i] = if Instant::now() >= job_deadline {
                        FAIL_CANCELLED
                    } else {
                        FAIL_TRANSIENT
                    };
                    continue;
                }
            };
        let body = match region.slot_slice(slot) {
            Ok(b) => b,
            Err(_) => {
                outcomes[i] = FAIL_LOCAL;
                continue;
            }
        };
        if let Err(e) = get_s3(&inner) {
            inner.record_config_error(&format!("PUT s3 unavailable: {e}"));
            outcomes[i] = FAIL_CONFIG;
            continue;
        }
        let xxh3 = xxh3_hex(body);
        let mut headers = BTreeMap::new();
        headers.insert("kv-fmt".to_string(), "1".to_string());
        headers.insert("kv-ns".to_string(), ns_id.clone());
        headers.insert("kv-key".to_string(), key_id_final.clone());
        headers.insert("kv-len".to_string(), inner.row_bytes.to_string());
        headers.insert("kv-xxh3".to_string(), xxh3.clone());
        headers.insert("kv-pos".to_string(), meta.pos.to_string());
        headers.insert("kv-parent".to_string(), meta.parent.clone());
        headers.insert("kv-writer".to_string(), inner.cfg.instance_id.clone());
        headers.insert("kv-class".to_string(), meta.class.clone());
        let mac_key = inner.control.lock().unwrap().mac_key.clone();
        if let Some(key) = mac_key.as_deref() {
            headers.insert(
                "kv-mac".to_string(),
                kv_mac_hex(key, &ns_id, &key_id_final, &xxh3),
            );
        }
        let obj_key = match object_key_from_offload(&ns_id, &job.keys[i]) {
            Ok(k) => k,
            Err(_) => {
                outcomes[i] = FAIL_LOCAL;
                continue;
            }
        };
        let mut attempt = 0u32;
        let mut success = false;
        let mut last_status = 0u16;
        let mut cancelled = false;
        let mut last_elapsed = 0.0f64;
        let mut refreshed = false;
        loop {
            attempt += 1;
            let now_i = Instant::now();
            if now_i >= job_deadline {
                cancelled = true;
                break;
            }
            let s3_now = match get_s3(&inner) {
                Ok(s) => s,
                Err(e) => {
                    inner.record_config_error(&format!("PUT s3 unavailable: {e}"));
                    last_status = 0;
                    break;
                }
            };
            let attempt_start = Instant::now();
            let call_deadline = now_i
                + Duration::from_millis(inner.cfg.io.put_timeout_ms)
                    .min(job_deadline.saturating_duration_since(now_i));
            let res = tokio::time::timeout_at(
                call_deadline.into(),
                s3_now.put(&inner.cfg.bucket, &obj_key, body, &headers),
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
                        continue;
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
            outcomes[i] = FAIL_OK;
            ok[i] = true;
            written[i] = true;
            inner.presence.write().unwrap().add_own_write(&kid);
            inner.metrics.add_put_bytes(body.len() as u64);
            inner
                .write_breaker
                .lock()
                .unwrap()
                .record_success(now_s, last_elapsed);
            publish_objs.push(ObjMeta {
                key: key_id_final.clone(),
                len: inner.row_bytes as u32,
                pos: meta.pos,
                parent: meta.parent.clone(),
                class: meta.class.clone(),
                xxh3,
            });
            release_keys.retain(|k| k != &key_id_final);
        } else {
            let code = if cancelled {
                FAIL_CANCELLED
            } else if (400..500).contains(&last_status) && last_status != 408 && last_status != 429
            {
                inner.record_config_error(&format!(
                    "PUT status {last_status} for bucket {}",
                    inner.cfg.bucket
                ));
                FAIL_CONFIG
            } else {
                FAIL_TRANSIENT
            };
            outcomes[i] = code;
            // R2-37: per-attempt timeouts/cancellations count into the write breaker.
            inner
                .write_breaker
                .lock()
                .unwrap()
                .record_error(now_s, last_elapsed);
        }
    }

    remove_pending(&inner, &kids);
    // If publish failed earlier we still keep release independent; publishes
    // are enqueued after completion below (EF-12).
    let written_count = written.iter().filter(|b| **b).count() as u64;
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
    // EF-12: completion is reported first; publish/release are async and
    // retried via bounded pending queues.
    if !publish_objs.is_empty() {
        let ns_now = inner.current_ns_id();
        if ns_now != ns_id {
            eprintln!(
                "kvs3-engine: dropping {} publish(es) from stale epoch ns",
                publish_objs.len()
            );
        } else {
            inner.enqueue_publishes(&ns_id, publish_objs);
        }
    }
    if !release_keys.is_empty() {
        inner.enqueue_releases(&ns_id, release_keys);
        inner.notify_publish.notify_one();
    }
    comp
}
