use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kvs3_common::key::{key_id_from_offload, object_key_from_offload};
use kvs3_common::proto::ObjMeta;
use kvs3_common::s3::ObjectStore;
use kvs3_common::xxh3::{kv_mac_hex, xxh3_hex};

use crate::{
    get_kvcat, get_s3, mono_now_ms, unix_secs_f64, CompletionData, EngineInner, PutJob,
    CLAIM_TTL_S, FAIL_CANCELLED, FAIL_CONFIG, FAIL_LOCAL, FAIL_OK, FAIL_TRANSIENT,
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

pub(crate) async fn run_put_job(inner: Arc<EngineInner>, job: PutJob) -> CompletionData {
    let n = job.keys.len();
    let mut outcomes = vec![FAIL_TRANSIENT; n];
    let mut ok = vec![false; n];
    let mut written = vec![false; n];
    let start = Instant::now();
    let job_deadline = start + Duration::from_millis(inner.cfg.io.put_timeout_ms);
    let _write_guard = WriteBytesGuard {
        inner: inner.clone(),
        bytes: (n as u64).saturating_mul(inner.row_bytes as u64),
    };
    let kids: Vec<Option<String>> = job
        .keys
        .iter()
        .map(|k| key_id_from_offload(k).ok())
        .collect();
    let ns_id = job.ns_id.clone();
    let claim_ttl_s = CLAIM_TTL_S.max(inner.cfg.io.put_timeout_ms / 1000 + 10);

    let key_ids: Vec<String> = kids
        .iter()
        .enumerate()
        .map(|(i, k)| k.clone().unwrap_or_else(|| format!("__invalid_{i}")))
        .collect();
    let mut claimed: Option<Vec<String>> = None;
    let mut claim_failed = false;
    if let Ok(kvcat) = get_kvcat(&inner) {
        match tokio::time::timeout(
            Duration::from_millis(1000),
            kvcat.claim(&ns_id, &inner.cfg.instance_id, claim_ttl_s, &key_ids),
        )
        .await
        {
            Ok(Ok(res)) if res.len() == n => claimed = Some(res),
            _ => claim_failed = true,
        }
    } else {
        claim_failed = true;
    }
    if claim_failed && !inner.cfg.write_policy.allow_unclaimed_writes {
        {
            let mut p = inner.presence.write().unwrap();
            for kid in kids.iter().flatten() {
                p.remove_pending_write(kid);
            }
        }
        return CompletionData {
            job_id: job.job_id,
            ok: vec![false; n],
            failures: vec![FAIL_TRANSIENT; n],
            bytes: 0,
            seconds: start.elapsed().as_secs_f64(),
            finished_at: unix_secs_f64(),
            release_token: 0,
        };
    }

    let mut publish_objs: Vec<ObjMeta> = Vec::new();
    let mut release_keys: Vec<String> = Vec::new();
    for i in 0..n {
        let Some(kid) = kids[i].clone() else {
            outcomes[i] = FAIL_LOCAL;
            continue;
        };
        if inner.closed.load(std::sync::atomic::Ordering::Relaxed)
            || inner.draining.load(std::sync::atomic::Ordering::Relaxed)
            || Instant::now() >= job_deadline
        {
            outcomes[i] = FAIL_CANCELLED;
            continue;
        }
        let meta = &job.meta[i];
        let key_id_final = if meta.key.is_empty() {
            kid.clone()
        } else {
            meta.key.clone()
        };
        match &claimed {
            Some(res) => match res[i].as_str() {
                "exists" => {
                    outcomes[i] = FAIL_OK;
                    ok[i] = true;
                    continue;
                }
                "busy" | "tombstoned" => {
                    outcomes[i] = FAIL_TRANSIENT;
                    continue;
                }
                "granted" => release_keys.push(key_id_final.clone()),
                _ => {
                    outcomes[i] = FAIL_TRANSIENT;
                    continue;
                }
            },
            None => {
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
        }
        let slot = job.slots.get(i).copied().unwrap_or(-1);
        let region = match inner.slot_region.read().unwrap().clone() {
            Some(r) => r,
            None => {
                outcomes[i] = FAIL_LOCAL;
                continue;
            }
        };
        let slot_ok = region.slot_slice(slot).is_ok();
        if !slot_ok {
            outcomes[i] = FAIL_LOCAL;
            continue;
        }
        let permit =
            match tokio::time::timeout_at(job_deadline.into(), inner.put_sem.acquire()).await {
                Ok(Ok(p)) => p,
                _ => {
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
        let s3 = match get_s3(&inner) {
            Ok(s) => s,
            Err(_) => {
                outcomes[i] = FAIL_CONFIG;
                continue;
            }
        };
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
        let mut last_elapsed;
        loop {
            attempt += 1;
            let attempt_start = Instant::now();
            let call_deadline = Instant::now()
                + Duration::from_millis(inner.cfg.io.put_timeout_ms)
                    .min(job_deadline.saturating_duration_since(Instant::now()));
            let res = tokio::time::timeout_at(
                call_deadline.into(),
                s3.put(&inner.cfg.bucket, &obj_key, body, &headers),
            )
            .await;
            last_elapsed = attempt_start.elapsed().as_secs_f64();
            match res {
                Ok(Ok(r)) if r.status == 200 => {
                    success = true;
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
                _ => {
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
                key: key_id_final,
                len: inner.row_bytes as u32,
                pos: meta.pos,
                parent: meta.parent.clone(),
                class: meta.class.clone(),
                xxh3,
            });
            release_keys.retain(|k| k != &kid);
        } else {
            outcomes[i] =
                if (400..500).contains(&last_status) && last_status != 408 && last_status != 429 {
                    FAIL_CONFIG
                } else {
                    FAIL_TRANSIENT
                };
            inner
                .write_breaker
                .lock()
                .unwrap()
                .record_error(now_s, last_elapsed);
        }
    }

    let ns_now = inner.current_ns_id();
    if !publish_objs.is_empty() {
        if ns_now != ns_id {
            // Namespace switched mid-job; drop stale publishes.
            eprintln!(
                "kvs3-engine: dropping {} publish(es) from stale epoch ns",
                publish_objs.len()
            );
        } else {
            let mut failed = true;
            if let Ok(kvcat) = get_kvcat(&inner) {
                if tokio::time::timeout(
                    Duration::from_millis(1000),
                    kvcat.publish(&ns_id, &inner.cfg.instance_id, &publish_objs),
                )
                .await
                .map(|r| r.is_ok())
                .unwrap_or(false)
                {
                    failed = false;
                }
            }
            if failed {
                let mut ctrl = inner.control.lock().unwrap();
                for o in publish_objs {
                    ctrl.pending_publishes.push((ns_id.clone(), o));
                }
            }
        }
    }
    if !release_keys.is_empty() {
        if let Ok(kvcat) = get_kvcat(&inner) {
            let _ = tokio::time::timeout(
                Duration::from_millis(500),
                kvcat.release(&ns_id, &inner.cfg.instance_id, &release_keys),
            )
            .await;
        }
    }
    {
        let mut p = inner.presence.write().unwrap();
        for kid in kids.iter().flatten() {
            p.remove_pending_write(kid);
        }
    }
    let written_count = written.iter().filter(|b| **b).count() as u64;
    CompletionData {
        job_id: job.job_id,
        ok,
        failures: outcomes,
        bytes: written_count * inner.row_bytes as u64,
        seconds: start.elapsed().as_secs_f64(),
        finished_at: unix_secs_f64(),
        release_token: 0,
    }
}
