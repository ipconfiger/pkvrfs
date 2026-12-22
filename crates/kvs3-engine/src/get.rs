use std::sync::Arc;
use std::time::{Duration, Instant};

use kvs3_common::key::{key_id_from_offload, object_key_from_offload};
use kvs3_common::s3::{ObjectStore, StoreError};

use crate::config::K_WAY;
use crate::{
    get_s3, mono_now_ms, unix_secs_f64, verify_get, CompletionData, EngineInner, GetJob,
    VerifyReason,
};

struct ReadGuard {
    inner: Arc<EngineInner>,
    bytes: u64,
}

impl Drop for ReadGuard {
    fn drop(&mut self) {
        {
            let mut b = self.inner.budget.lock().unwrap();
            b.inflight_read_bytes = b.inflight_read_bytes.saturating_sub(self.bytes);
        }
        self.inner.notify_budget.notify_one();
    }
}

async fn fetch_one(inner: &Arc<EngineInner>, job: &GetJob, idx: usize) -> bool {
    let key = &job.keys[idx];
    let slot = job.slots.get(idx).copied().unwrap_or(-1);
    let kid = match key_id_from_offload(key) {
        Ok(k) => k,
        Err(_) => return false,
    };
    let region = match *inner.slot_region.read().unwrap() {
        Some(r) => r,
        None => return false,
    };
    // Bounds check up front; out-of-range slots never issue a write.
    if region.slot_slice(slot).is_err() {
        return false;
    }
    if Instant::now() >= job.deadline {
        return false;
    }
    // Global in-flight read object limit.
    let _permit = match tokio::time::timeout_at(job.deadline.into(), inner.get_sem.acquire()).await
    {
        Ok(Ok(p)) => p,
        _ => return false,
    };
    // Q_max in-flight byte limit.
    let row = inner.row_bytes as f64;
    loop {
        if Instant::now() >= job.deadline {
            return false;
        }
        let qmax = inner.budget.lock().unwrap().q_max();
        let ok = {
            let mut b = inner.budget.lock().unwrap();
            let fits = (b.inflight_read_bytes as f64) + row <= qmax;
            if fits {
                b.inflight_read_bytes += inner.row_bytes as u64;
                true
            } else {
                false
            }
        };
        if ok {
            break;
        }
        if tokio::time::timeout_at(job.deadline.into(), inner.notify_budget.notified())
            .await
            .is_err()
        {
            return false;
        }
    }
    let _guard = ReadGuard {
        inner: inner.clone(),
        bytes: inner.row_bytes as u64,
    };

    let start = Instant::now();
    let s3 = match get_s3(inner) {
        Ok(s) => s,
        Err(_) => return false,
    };
    let ns_id = inner.current_ns_id();
    let obj_key = match object_key_from_offload(&ns_id, key) {
        Ok(k) => k,
        Err(_) => return false,
    };
    let per_timeout = Instant::now() + Duration::from_millis(inner.cfg.io.get_timeout_ms);
    let fetch_deadline = job.deadline.min(per_timeout);
    let res =
        tokio::time::timeout_at(fetch_deadline.into(), s3.get(&inner.cfg.bucket, &obj_key)).await;
    let elapsed = start.elapsed().as_secs_f64();
    let now_s = mono_now_ms() as f64 / 1000.0;
    let resp = match res {
        Err(_) => {
            inner.breaker.lock().unwrap().record_error(now_s, elapsed);
            return false;
        }
        Ok(Err(e)) => match e {
            StoreError::Chunked
            | StoreError::MissingContentLength
            | StoreError::ShortBody { .. } => {
                inner.metrics.verify_fail("len");
                inner.mark_absent_key(&kid, "len", true);
                return false;
            }
            other => {
                let _ = other;
                inner.breaker.lock().unwrap().record_error(now_s, elapsed);
                return false;
            }
        },
        Ok(Ok(r)) => r,
    };
    if resp.status == 404 {
        inner.mark_absent_key(&kid, "404", false);
        return false;
    }
    if resp.status != 200 {
        inner.metrics.verify_fail("status");
        if resp.status >= 500 {
            inner.breaker.lock().unwrap().record_error(now_s, elapsed);
        } else {
            inner.mark_absent_key(&kid, "status", true);
        }
        return false;
    }
    let parent = job.parents.get(idx).map(|p| p.as_slice()).unwrap_or(&[]);
    let mac_key = inner.control.lock().unwrap().mac_key.clone();
    if let Err(reason) = verify_get(
        &resp,
        &ns_id,
        &kid,
        parent,
        inner.row_bytes,
        mac_key.as_deref(),
    ) {
        let r = reason.as_str();
        inner.metrics.verify_fail(r);
        if reason != VerifyReason::Slot {
            inner.mark_absent_key(&kid, r, true);
        }
        return false;
    }
    if Instant::now() >= job.deadline {
        return false;
    }
    if region.write_slot(slot, &resp.body).is_err() {
        return false;
    }
    inner.breaker.lock().unwrap().record_success(now_s, elapsed);
    let bytes = resp.body.len() as u64;
    inner.metrics.add_get_bytes(bytes);
    inner.budget.lock().unwrap().on_get_bytes(bytes);
    inner.queue_access(&kid);
    true
}

pub(crate) async fn run_get_job(inner: Arc<EngineInner>, job: GetJob) -> CompletionData {
    let n = job.keys.len();
    let mut ok = vec![false; n];
    let start = Instant::now();
    let mut idx = 0usize;
    while idx < n {
        if inner.closed.load(std::sync::atomic::Ordering::Relaxed) || Instant::now() >= job.deadline
        {
            break;
        }
        let end = (idx + K_WAY).min(n);
        let mut futs = Vec::new();
        for i in idx..end {
            futs.push(fetch_one(&inner, &job, i));
        }
        let results = futures::future::join_all(futs).await;
        for (off, r) in results.into_iter().enumerate() {
            ok[idx + off] = r;
        }
        idx = end;
    }
    let ok_count = ok.iter().filter(|b| **b).count() as u64;
    CompletionData {
        job_id: job.job_id,
        ok,
        bytes: ok_count * inner.row_bytes as u64,
        seconds: start.elapsed().as_secs_f64(),
        finished_at: unix_secs_f64(),
        release_token: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvs3_common::key::OffloadKey;

    #[test]
    fn body_hash_helper_is_stable() {
        let k = OffloadKey {
            block_hash: vec![1; 32],
            group_idx: 0,
        }
        .to_bytes();
        assert!(key_id_from_offload(&k).is_ok());
    }
}
