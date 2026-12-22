use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kvs3_common::key::{key_id_from_offload, object_key_from_offload};
use kvs3_common::proto::ObjMeta;
use kvs3_common::s3::ObjectStore;
use kvs3_common::xxh3::{kv_mac_hex, xxh3_hex};

use crate::{
    get_kvcat, get_s3, mono_now_ms, unix_secs_f64, CompletionData, EngineInner, PutJob, CLAIM_TTL_S,
};

pub(crate) async fn run_put_job(inner: Arc<EngineInner>, job: PutJob) -> CompletionData {
    let n = job.keys.len();
    let mut ok = vec![false; n];
    let mut written = vec![false; n];
    let start = Instant::now();
    let job_deadline = start + Duration::from_millis(inner.cfg.io.put_timeout_ms);
    let kids: Vec<Option<String>> = job
        .keys
        .iter()
        .map(|k| key_id_from_offload(k).ok())
        .collect();
    let ns_id = inner.current_ns_id();

    let key_ids: Vec<String> = kids
        .iter()
        .enumerate()
        .map(|(i, k)| k.clone().unwrap_or_else(|| format!("__invalid_{i}")))
        .collect();
    let mut claimed: Option<Vec<String>> = None;
    if let Ok(kvcat) = get_kvcat(&inner) {
        if let Ok(res) = kvcat
            .claim(&ns_id, &inner.cfg.instance_id, CLAIM_TTL_S, &key_ids)
            .await
        {
            if res.len() == n {
                claimed = Some(res);
            }
        }
    }

    let mut publish_objs: Vec<ObjMeta> = Vec::new();
    for i in 0..n {
        let Some(kid) = kids[i].clone() else {
            continue;
        };
        let meta = &job.meta[i];
        let key_id_final = if meta.key.is_empty() {
            kid.clone()
        } else {
            meta.key.clone()
        };
        match &claimed {
            Some(res) => match res[i].as_str() {
                "exists" | "busy" | "tombstoned" => {
                    ok[i] = true;
                    continue;
                }
                _ => {}
            },
            None => {
                let present = inner
                    .presence
                    .write()
                    .unwrap()
                    .maybe_present(&kid, mono_now_ms());
                if present {
                    ok[i] = true;
                    continue;
                }
            }
        }
        let slot = job.slots.get(i).copied().unwrap_or(-1);
        let region = match *inner.slot_region.read().unwrap() {
            Some(r) => r,
            None => continue,
        };
        let body = match region.read_slot(slot) {
            Ok(b) => b,
            Err(_) => continue,
        };
        let permit = match inner.put_sem.acquire().await {
            Ok(p) => p,
            Err(_) => continue,
        };
        let s3 = match get_s3(&inner) {
            Ok(s) => s,
            Err(_) => continue,
        };
        let xxh3 = xxh3_hex(&body);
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
            Err(_) => continue,
        };
        let mut attempt = 0;
        let mut success = false;
        let mut last_status = 0u16;
        loop {
            attempt += 1;
            let call_deadline = Instant::now() + Duration::from_millis(inner.cfg.io.put_timeout_ms);
            let res = tokio::time::timeout_at(
                call_deadline.into(),
                s3.put(&inner.cfg.bucket, &obj_key, &body, &headers),
            )
            .await;
            match res {
                Ok(Ok(r)) if r.status == 200 => {
                    success = true;
                    break;
                }
                Ok(Ok(r)) => {
                    last_status = r.status;
                    if r.status == 503 && attempt == 1 && Instant::now() < job_deadline {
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
        if success {
            ok[i] = true;
            written[i] = true;
            inner.presence.write().unwrap().add_own_write(&kid);
            inner.metrics.add_put_bytes(body.len() as u64);
            publish_objs.push(ObjMeta {
                key: key_id_final,
                len: inner.row_bytes as u32,
                pos: meta.pos,
                parent: meta.parent.clone(),
                class: meta.class.clone(),
                xxh3,
            });
        } else if last_status >= 500 || last_status == 0 {
            let now_s = mono_now_ms() as f64 / 1000.0;
            inner
                .breaker
                .lock()
                .unwrap()
                .record_error(now_s, start.elapsed().as_secs_f64());
        }
    }

    if !publish_objs.is_empty() {
        let ns_now = inner.current_ns_id();
        let mut failed = true;
        if let Ok(kvcat) = get_kvcat(&inner) {
            if kvcat
                .publish(&ns_now, &inner.cfg.instance_id, &publish_objs)
                .await
                .is_ok()
            {
                failed = false;
            }
        }
        if failed {
            inner
                .control
                .lock()
                .unwrap()
                .pending_publishes
                .extend(publish_objs);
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
        bytes: written_count * inner.row_bytes as u64,
        seconds: start.elapsed().as_secs_f64(),
        finished_at: unix_secs_f64(),
        release_token: 0,
    }
}
