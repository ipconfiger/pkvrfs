use std::borrow::Cow;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::stream::{FuturesUnordered, StreamExt};
use kvs3_common::key::key_id_from_offload_into;
use kvs3_common::key::object_key_from_offload;
use kvs3_common::key::object_key_from_offload_into;
use kvs3_common::s3::{GetSpec, IntoResponse, RdmaHeaders, StoreError};

use crate::config::K_WAY;
use crate::{
    get_s3, mono_finished_at, mono_now_ms, refresh_s3_credentials, CompletionData, EngineInner,
    GetJob, FAIL_CANCELLED, FAIL_CONFIG, FAIL_CORRUPT, FAIL_LOCAL, FAIL_NOT_FOUND, FAIL_OK,
    FAIL_TRANSIENT, KEY_COOLDOWN_DEFAULT_MS,
};

struct ReadGuard {
    inner: Arc<EngineInner>,
    bytes: u64,
    /// True once finish_success has returned the inflight bytes and recorded
    /// the completed GET window bytes in one budget-lock acquisition.
    settled: bool,
}

impl ReadGuard {
    /// Success path: release inflight bytes and record completed GET bytes
    /// under a single budget lock, then wake one budget waiter.
    fn finish_success(&mut self, bytes: u64) {
        if self.settled {
            return;
        }
        {
            let mut b = self.inner.budget.lock().unwrap();
            b.inflight_read_bytes = b.inflight_read_bytes.saturating_sub(self.bytes);
            b.on_get_bytes(bytes);
        }
        self.settled = true;
        self.inner.notify_budget.notify_one();
    }
}

impl Drop for ReadGuard {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        {
            let mut b = self.inner.budget.lock().unwrap();
            b.inflight_read_bytes = b.inflight_read_bytes.saturating_sub(self.bytes);
        }
        // One release frees room for a single queued object; wake one waiter.
        // Heartbeat/timer ticks still use notify_waiters.
        self.inner.notify_budget.notify_one();
    }
}

fn s3_error_code(body: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(body);
    let start = text.find("<Code>")? + 6;
    let end = text[start..].find("</Code>")?;
    Some(text[start..start + end].trim().to_string())
}

fn cooldown_key(inner: &Arc<EngineInner>, key: &[u8], reason: &str) {
    inner.presence.write().unwrap().mark_cooldown_raw(
        key,
        mono_now_ms(),
        KEY_COOLDOWN_DEFAULT_MS,
        reason,
    );
}

struct CallFlags {
    uncertain: bool,
    rdma_fallback: bool,
}

async fn call_get_into(
    s3: &Arc<kvs3_common::s3::http1::S3Store>,
    bucket: &str,
    obj_key: &str,
    spec: &GetSpec<'_>,
    dst: &mut [u8],
    fetch_deadline: Instant,
    rdma: Option<&RdmaHeaders>,
) -> (Result<IntoResponse, StoreError>, CallFlags) {
    match tokio::time::timeout_at(
        fetch_deadline.into(),
        s3.get_into_rdma(bucket, obj_key, spec, dst, rdma),
    )
    .await
    {
        Ok(outcome) => {
            let flags = CallFlags {
                uncertain: outcome.uncertain,
                rdma_fallback: outcome.rdma_fallback,
            };
            (outcome.result, flags)
        }
        Err(_) => {
            // The timeout fired after request headers may have been sent; a
            // native transfer could still land in dst later.
            let attempted = rdma.is_some();
            (
                Err(StoreError::Timeout("get_into timeout".into())),
                CallFlags {
                    uncertain: attempted,
                    rdma_fallback: false,
                },
            )
        }
    }
}

async fn fetch_one(inner: &Arc<EngineInner>, job: &Arc<GetJob>, idx: usize) -> (u8, bool) {
    let (code, uncertain) = fetch_one_inner(inner, job, idx).await;
    if uncertain {
        inner.metrics.inc_rdma_uncertain();
        inner.note_rdma_failure();
        if code == FAIL_OK {
            // An uncertain RDMA outcome must never be reported as success.
            return (FAIL_TRANSIENT, true);
        }
    }
    (code, uncertain)
}

fn prefetch_fail(inner: &Arc<EngineInner>, key: &[u8], token: u64, epoch: u64) {
    let _ = inner.fail_prefetch(key, token, epoch);
    inner.metrics.inc_prefetch_drop();
}

/// W8 async scratch prefetch task for one key. Reuses the normal GET
/// verification path (ns_id, canonical key id, object key, parent, MAC key,
/// expected length) over plain HTTP into a scratch Vec<u8> (never RDMA and
/// never a vLLM primary slot). Only validated data is promoted to Ready;
/// failures remove the entry and count prefetch_drops without touching
/// presence, cooldowns or breakers.
pub(crate) async fn prefetch_one(
    inner: Arc<EngineInner>,
    key: Vec<u8>,
    parent: Vec<u8>,
    _req_id: String,
    ns_id: String,
    token: u64,
    epoch: u64,
) {
    if inner.closed.load(std::sync::atomic::Ordering::Relaxed)
        || inner.draining.load(std::sync::atomic::Ordering::Relaxed)
        || inner.current_ns_id() != ns_id
    {
        prefetch_fail(&inner, &key, token, epoch);
        return;
    }
    {
        let c = inner.prefetch.lock().unwrap();
        let live = c.epoch == epoch
            && matches!(
                c.entries.get(&key),
                Some(e)
                    if e.token == token
                        && e.ns_id == ns_id
                        && e.expires_at > Instant::now()
                        && matches!(e.state, crate::PrefetchState::InFlight)
            );
        if !live {
            drop(c);
            prefetch_fail(&inner, &key, token, epoch);
            return;
        }
    }
    let mut kid_buf = [0u8; 176];
    let kid = match key_id_from_offload_into(&key, &mut kid_buf)
        .ok()
        .and_then(|n| std::str::from_utf8(&kid_buf[..n]).ok())
    {
        Some(k) => k,
        None => {
            prefetch_fail(&inner, &key, token, epoch);
            return;
        }
    };
    let mut parent_buf = [0u8; 176];
    let expected_parent: &str = if parent.is_empty() {
        "-"
    } else {
        match key_id_from_offload_into(&parent, &mut parent_buf)
            .ok()
            .and_then(|n| std::str::from_utf8(&parent_buf[..n]).ok())
        {
            Some(k) => k,
            None => {
                prefetch_fail(&inner, &key, token, epoch);
                return;
            }
        }
    };
    let (s3, mac_key) = match inner.get_s3_and_mac_key() {
        Ok(v) => v,
        Err(_) => {
            prefetch_fail(&inner, &key, token, epoch);
            return;
        }
    };
    let mut obj_buf = [0u8; 512];
    let obj_owned: String;
    let obj_key: &str = match object_key_from_offload_into(&ns_id, &key, &mut obj_buf) {
        Ok(n) => match std::str::from_utf8(&obj_buf[..n]) {
            Ok(s) => s,
            Err(_) => {
                prefetch_fail(&inner, &key, token, epoch);
                return;
            }
        },
        Err(kvs3_common::key::KeyError::BufferTooSmall(_)) => {
            obj_owned = match object_key_from_offload(&ns_id, &key) {
                Ok(k) => k,
                Err(_) => {
                    prefetch_fail(&inner, &key, token, epoch);
                    return;
                }
            };
            &obj_owned
        }
        Err(_) => {
            prefetch_fail(&inner, &key, token, epoch);
            return;
        }
    };
    let row_bytes = inner.row_bytes;
    let spec = GetSpec {
        expected_len: row_bytes,
        ns_id: &ns_id,
        key_id: kid,
        parent: expected_parent,
        mac_key,
    };
    let mut buf = vec![0u8; row_bytes];
    let deadline = Instant::now() + Duration::from_millis(inner.cfg.io.get_timeout_ms.max(1));
    let mut outcome = match tokio::time::timeout_at(
        deadline.into(),
        s3.get_into_rdma(&inner.cfg.bucket, obj_key, &spec, &mut buf, None),
    )
    .await
    {
        Ok(o) => o,
        Err(_) => {
            prefetch_fail(&inner, &key, token, epoch);
            return;
        }
    };
    let prefetch_temp_miss = matches!(&outcome.result, Ok(r)
        if r.status == 404
            && s3_error_code(&r.error_body)
                .map(|c| c.eq_ignore_ascii_case("NoSuchKey"))
                .unwrap_or(false));
    if prefetch_temp_miss {
        if let Some(temp_bucket) = inner.get_temp_bucket().map(str::to_string) {
            outcome = match tokio::time::timeout_at(
                deadline.into(),
                s3.get_into_rdma(&temp_bucket, obj_key, &spec, &mut buf, None),
            )
            .await
            {
                Ok(o) => o,
                Err(_) => {
                    prefetch_fail(&inner, &key, token, epoch);
                    return;
                }
            };
        }
    }
    let ok = match &outcome.result {
        Ok(resp) => {
            !outcome.uncertain
                && !resp.rdma
                && !resp.rdma_fallback
                && resp.status == 200
                && resp.bytes_read == row_bytes
        }
        Err(_) => false,
    };
    if !ok {
        prefetch_fail(&inner, &key, token, epoch);
        return;
    }
    if inner.closed.load(std::sync::atomic::Ordering::Relaxed)
        || inner.draining.load(std::sync::atomic::Ordering::Relaxed)
        || inner.current_ns_id() != ns_id
    {
        prefetch_fail(&inner, &key, token, epoch);
        return;
    }
    if !inner.complete_prefetch(&key, token, epoch, &ns_id, buf) {
        inner.metrics.inc_prefetch_drop();
    }
}

async fn fetch_one_inner(inner: &Arc<EngineInner>, job: &Arc<GetJob>, idx: usize) -> (u8, bool) {
    if inner.closed.load(std::sync::atomic::Ordering::Relaxed)
        || inner.draining.load(std::sync::atomic::Ordering::Relaxed)
    {
        return (FAIL_CANCELLED, false);
    }
    if !inner.read_breaker_closed() {
        return (FAIL_CANCELLED, false);
    }
    let key = job.key(idx);
    let slot = job.slots.get(idx).copied().unwrap_or(-1);
    // R2-23: deterministic per-key failure cooldown fast-fails without S3.
    // Format the key id once on the stack and reuse the borrowed &str for the
    // cooldown check, header verification spec, and failure/success paths.
    let mut kid_buf = [0u8; 176];
    let kid = match key_id_from_offload_into(key, &mut kid_buf)
        .ok()
        .and_then(|n| std::str::from_utf8(&kid_buf[..n]).ok())
    {
        Some(k) => k,
        None => return (FAIL_LOCAL, false),
    };
    let now_ms = mono_now_ms();
    let invalid_key = {
        let p = inner.presence.read().unwrap();
        p.in_cooldown_raw(key, now_ms)
    };
    if invalid_key {
        return (FAIL_LOCAL, false);
    }
    let region = match inner.slot_region.read().unwrap().clone() {
        Some(r) => r,
        None => return (FAIL_LOCAL, false),
    };
    if region.slot_slice(slot).is_err() {
        return (FAIL_LOCAL, false);
    }
    if Instant::now() >= job.deadline {
        return (FAIL_CANCELLED, false);
    }
    // EF-4 residual: byte budget is reserved BEFORE the global object permit,
    // and Notified is registered before the budget check (no lost wakeups).
    // q_max and the fit check share ONE budget lock per attempt instead of
    // taking a separate q_max lock before the loop.
    loop {
        if Instant::now() >= job.deadline {
            return (FAIL_CANCELLED, false);
        }
        let notified = inner.notify_budget.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let fits = {
            let mut b = inner.budget.lock().unwrap();
            let qmax = b.q_max().max((inner.row_bytes * K_WAY) as f64);
            let fits = (b.inflight_read_bytes as f64) + (inner.row_bytes as f64) <= qmax;
            if fits {
                b.inflight_read_bytes += inner.row_bytes as u64;
            } else {
                b.note_read_blocked();
            }
            fits
        };
        if fits {
            break;
        }
        let wait = job.deadline.saturating_duration_since(Instant::now());
        if wait.is_zero() {
            return (FAIL_CANCELLED, false);
        }
        tokio::select! {
            _ = notified => {}
            _ = tokio::time::sleep(wait) => {}
        }
    }
    let mut read_guard = ReadGuard {
        inner: inner.clone(),
        bytes: inner.row_bytes as u64,
        settled: false,
    };
    let _permit = match tokio::time::timeout_at(job.deadline.into(), inner.get_sem.acquire()).await
    {
        Ok(Ok(p)) => p,
        _ => return (FAIL_CANCELLED, false),
    };

    if Instant::now() >= job.deadline {
        return (FAIL_CANCELLED, false);
    }
    let start = Instant::now();
    // Borrow the namespace id on the stack (copy under the read lock, then
    // release the guard before any await) to avoid a per-object String clone.
    let mut ns_buf = [0u8; 256];
    let ns_borrow: Cow<'_, str> = {
        let ns = inner.ns.read().unwrap();
        let bytes = ns.ns_id.as_bytes();
        if bytes.len() <= ns_buf.len() {
            ns_buf[..bytes.len()].copy_from_slice(bytes);
            Cow::Borrowed(std::str::from_utf8(&ns_buf[..bytes.len()]).unwrap_or(""))
        } else {
            Cow::Owned(ns.ns_id.clone())
        }
    };
    let ns_id: &str = ns_borrow.as_ref();
    // W8: consult the scratch prefetch cache after slot/budget/permit are
    // secured and before constructing any S3 request. A Ready entry is copied
    // into the slot and settled like a successful GET (counted as bytes_get,
    // not zero-copy). InFlight falls through to a normal S3 GET without
    // waiting; stale/wrong-ns/wrong-length entries are discarded.
    match inner
        .prefetch
        .lock()
        .unwrap()
        .take_ready(key, ns_id, Instant::now())
    {
        crate::PrefetchTake::Ready(data) => {
            let dst = match unsafe { region.slot_mut(slot) } {
                Ok(d) => d,
                Err(_) => return (FAIL_LOCAL, false),
            };
            if dst.len() != data.len() {
                inner.metrics.inc_prefetch_drop();
            } else {
                dst.copy_from_slice(&data);
                let elapsed = start.elapsed().as_secs_f64();
                let now_s = mono_now_ms() as f64 / 1000.0;
                inner.breaker.lock().unwrap().record_success(now_s, elapsed);
                if inner.presence.read().unwrap().has_cooldown_raw(key) {
                    inner.presence.write().unwrap().clear_cooldown_raw(key);
                }
                let bytes = data.len() as u64;
                inner.metrics.inc_prefetch_hit();
                inner.metrics.add_get_bytes(bytes);
                read_guard.finish_success(bytes);
                inner.queue_access_raw(key);
                return (FAIL_OK, false);
            }
        }
        crate::PrefetchTake::InFlight | crate::PrefetchTake::Miss => {}
        crate::PrefetchTake::Discard => {
            inner.metrics.inc_prefetch_drop();
        }
    }
    // One control-lock acquisition yields both the S3 store and the derived
    // MAC key (previously two separate control locks on every GET).
    let (s3, mac_key) = match inner.get_s3_and_mac_key() {
        Ok(v) => v,
        Err(e) => {
            inner.record_config_error(&format!("GET s3 unavailable: {e}"));
            return (FAIL_CONFIG, false);
        }
    };
    // Stack-format object key (kv/{ns}/{hex2}/{hex2}/{hex}-g{group}.kv) and
    // borrow it for the S3 call instead of allocating 4 Strings per object.
    let mut obj_buf = [0u8; 512];
    let obj_owned: String;
    let obj_key: &str = match object_key_from_offload_into(ns_id, key, &mut obj_buf) {
        Ok(n) => match std::str::from_utf8(&obj_buf[..n]) {
            Ok(s) => s,
            Err(_) => return (FAIL_LOCAL, false),
        },
        Err(kvs3_common::key::KeyError::BufferTooSmall(_)) => {
            obj_owned = match object_key_from_offload(ns_id, key) {
                Ok(k) => k,
                Err(_) => return (FAIL_LOCAL, false),
            };
            &obj_owned
        }
        Err(_) => return (FAIL_LOCAL, false),
    };
    let parent = job.parent(idx);
    let mut parent_buf = [0u8; 176];
    let expected_parent: &str = if parent.is_empty() {
        "-"
    } else {
        match key_id_from_offload_into(parent, &mut parent_buf)
            .ok()
            .and_then(|n| std::str::from_utf8(&parent_buf[..n]).ok())
        {
            Some(k) => k,
            None => {
                cooldown_key(inner, key, "parent");
                return (FAIL_LOCAL, false);
            }
        }
    };
    let spec = GetSpec {
        expected_len: inner.row_bytes,
        ns_id,
        key_id: kid,
        parent: expected_parent,
        mac_key,
    };
    // Build the RDMA request headers (if a transport is active) before taking
    // the mutable slot slice, describing the exact destination row address.
    let slot_addr = match region.slot_addr(slot) {
        Ok(a) => a,
        Err(_) => return (FAIL_LOCAL, false),
    };
    let rdma_transport = inner.get_rdma_transport();
    let rdma_headers = match rdma_transport.as_ref() {
        Some(t) => match t.request_headers(slot_addr, inner.row_bytes) {
            Ok(h) => Some(RdmaHeaders {
                agent: h.agent,
                metadata: h.metadata,
                buffer: h.buffer,
            }),
            Err(e) => {
                eprintln!("kvs3-engine: RDMA headers unavailable ({e}); using HTTP GET");
                inner.metrics.inc_rdma_fallback();
                inner.note_rdma_failure();
                None
            }
        },
        None => None,
    };
    // The slot is exclusively owned by this object job until JobResult; header
    // validation happens inside get_into before any byte is written to dst.
    let dst = match unsafe { region.slot_mut(slot) } {
        Ok(d) => d,
        Err(_) => return (FAIL_LOCAL, false),
    };
    let per_timeout = Instant::now() + Duration::from_millis(inner.cfg.io.get_timeout_ms);
    let fetch_deadline = job.deadline.min(per_timeout);
    let main_bucket = inner.cfg.bucket.as_str();
    let (mut res, mut flags) = call_get_into(
        &s3,
        main_bucket,
        obj_key,
        &spec,
        dst,
        fetch_deadline,
        rdma_headers.as_ref(),
    )
    .await;
    if let Ok(ref r) = res {
        if r.rdma_declined {
            inner.metrics.inc_rdma_decline();
            inner.metrics.inc_rdma_fallback();
            inner.note_rdma_failure();
            let (r2, f2) =
                call_get_into(&s3, main_bucket, obj_key, &spec, dst, fetch_deadline, None).await;
            res = r2;
            flags = f2;
        } else if r.rdma_fallback || flags.rdma_fallback {
            inner.metrics.inc_rdma_fallback();
            inner.note_rdma_failure();
        }
    } else if flags.rdma_fallback {
        inner.metrics.inc_rdma_fallback();
        inner.note_rdma_failure();
    }
    // C-2 residual: on 401/403 signature errors reload credentials once and
    // retry the (still not body-written) request over plain HTTP.
    if let Ok(ref r) = res {
        if r.status == 401 || r.status == 403 {
            let code = s3_error_code(&r.error_body).unwrap_or_default();
            eprintln!(
                "kvs3-engine: GET status {} code '{}'; reloading credentials and retrying once",
                r.status, code
            );
            if refresh_s3_credentials(inner).is_ok() {
                if let Ok(s3b) = get_s3(inner) {
                    let (r2, f2) =
                        call_get_into(&s3b, main_bucket, obj_key, &spec, dst, fetch_deadline, None)
                            .await;
                    res = r2;
                    flags = f2;
                }
            }
        }
    }
    // Durability class routing: a NoSuchKey on the main bucket may live in the
    // configured temp bucket. Only a clear 404 NoSuchKey falls back; transient
    // errors, NoSuchBucket/AccessDenied and non-404 statuses do not.
    let temp_miss = matches!(res, Ok(ref r)
        if r.status == 404
            && s3_error_code(&r.error_body)
                .map(|c| c.eq_ignore_ascii_case("NoSuchKey"))
                .unwrap_or(false));
    let mut temp_retried = false;
    if temp_miss {
        if let Some(temp_bucket) = inner.get_temp_bucket().map(str::to_string) {
            temp_retried = true;
            let (mut r2, mut f2) = call_get_into(
                &s3,
                &temp_bucket,
                obj_key,
                &spec,
                dst,
                fetch_deadline,
                rdma_headers.as_ref(),
            )
            .await;
            if let Ok(ref r) = r2 {
                if r.rdma_declined {
                    inner.metrics.inc_rdma_decline();
                    inner.metrics.inc_rdma_fallback();
                    inner.note_rdma_failure();
                    let (r3, f3) =
                        call_get_into(&s3, &temp_bucket, obj_key, &spec, dst, fetch_deadline, None)
                            .await;
                    r2 = r3;
                    f2 = f3;
                } else if r.rdma_fallback || f2.rdma_fallback {
                    inner.metrics.inc_rdma_fallback();
                    inner.note_rdma_failure();
                }
            } else if f2.rdma_fallback {
                inner.metrics.inc_rdma_fallback();
                inner.note_rdma_failure();
            }
            if let Ok(ref r) = r2 {
                if (r.status == 401 || r.status == 403) && refresh_s3_credentials(inner).is_ok() {
                    if let Ok(s3b) = get_s3(inner) {
                        let (r3, f3) = call_get_into(
                            &s3b,
                            &temp_bucket,
                            obj_key,
                            &spec,
                            dst,
                            fetch_deadline,
                            None,
                        )
                        .await;
                        r2 = r3;
                        f2 = f3;
                    }
                }
            }
            res = r2;
            flags = f2;
        }
    }
    let elapsed = start.elapsed().as_secs_f64();
    let now_s = mono_now_ms() as f64 / 1000.0;
    let uncertain = flags.uncertain;
    let resp = match res {
        Err(StoreError::Timeout(_)) => {
            if Instant::now() >= job.deadline {
                return (FAIL_CANCELLED, uncertain);
            }
            inner.breaker.lock().unwrap().record_error(now_s, elapsed);
            return (FAIL_TRANSIENT, uncertain);
        }
        Err(
            StoreError::Chunked | StoreError::MissingContentLength | StoreError::ShortBody { .. },
        ) => {
            inner.metrics.verify_fail("len");
            inner.breaker.lock().unwrap().record_error(now_s, elapsed);
            return (FAIL_TRANSIENT, uncertain);
        }
        Err(StoreError::LengthMismatch { .. }) => {
            inner.metrics.verify_fail("len");
            inner.mark_absent_raw_key(key, "len", true);
            return (FAIL_CORRUPT, uncertain);
        }
        Err(StoreError::VerifyHeader(reason)) => {
            if reason == "parent" {
                inner.metrics.verify_fail("parent");
                cooldown_key(inner, key, "parent");
                return (FAIL_LOCAL, uncertain);
            }
            inner.metrics.verify_fail(&reason);
            inner.mark_absent_raw_key(key, &reason, true);
            return (FAIL_CORRUPT, uncertain);
        }
        Err(_) => {
            inner.breaker.lock().unwrap().record_error(now_s, elapsed);
            return (FAIL_TRANSIENT, uncertain);
        }
        Ok(r) => r,
    };
    if resp.status == 404 {
        match s3_error_code(&resp.error_body).as_deref() {
            Some(code) if code.eq_ignore_ascii_case("NoSuchKey") => {
                inner.mark_absent_raw_key(key, "404", false);
                return (FAIL_NOT_FOUND, uncertain);
            }
            Some(code)
                if code.eq_ignore_ascii_case("NoSuchBucket")
                    || code.eq_ignore_ascii_case("AccessDenied") =>
            {
                inner.metrics.verify_fail("status");
                inner.breaker.lock().unwrap().record_error(now_s, elapsed);
                let attempt_bucket = if temp_retried {
                    inner.get_temp_bucket().unwrap_or(main_bucket)
                } else {
                    main_bucket
                };
                inner.record_config_error(&format!("GET 404 {code} for bucket {attempt_bucket}"));
                if code.eq_ignore_ascii_case("AccessDenied") {
                    cooldown_key(inner, key, "403");
                }
                return (FAIL_CONFIG, uncertain);
            }
            _ => {
                inner.metrics.verify_fail("status");
                inner.breaker.lock().unwrap().record_error(now_s, elapsed);
                return (FAIL_TRANSIENT, uncertain);
            }
        }
    }
    if resp.status == 401 || resp.status == 403 {
        let code = s3_error_code(&resp.error_body).unwrap_or_default();
        inner.metrics.verify_fail("status");
        inner.breaker.lock().unwrap().record_error(now_s, elapsed);
        inner.record_config_error(&format!("GET status {} code {code}", resp.status));
        cooldown_key(inner, key, "403");
        return (FAIL_CONFIG, uncertain);
    }
    if resp.status != 200 {
        inner.metrics.verify_fail("status");
        inner.breaker.lock().unwrap().record_error(now_s, elapsed);
        if resp.status >= 500 || resp.status == 408 || resp.status == 429 {
            return (FAIL_TRANSIENT, uncertain);
        }
        inner.record_config_error(&format!("GET unexpected status {}", resp.status));
        return (FAIL_CONFIG, uncertain);
    }
    if resp.bytes_read != inner.row_bytes {
        inner.metrics.verify_fail("len");
        inner.breaker.lock().unwrap().record_error(now_s, elapsed);
        return (FAIL_TRANSIENT, uncertain);
    }
    if Instant::now() >= job.deadline {
        return (FAIL_CANCELLED, false);
    }
    inner.breaker.lock().unwrap().record_success(now_s, elapsed);
    // Only take the global presence write lock when this key actually has a
    // cooldown entry; the common success path needs a read lock only.
    if inner.presence.read().unwrap().has_cooldown_raw(key) {
        inner.presence.write().unwrap().clear_cooldown_raw(key);
    }
    let bytes = resp.bytes_read as u64;
    if resp.rdma {
        inner.metrics.add_rdma_get(bytes);
        inner.note_rdma_success();
    }
    inner.metrics.add_get_bytes(bytes);
    inner.metrics.add_zero_copy_get(bytes);
    // Single budget lock: release inflight bytes and record window bytes.
    read_guard.finish_success(bytes);
    // Zero-allocation access report: store the compact raw key; kid strings
    // are formatted by the 1 Hz report loop.
    inner.queue_access_raw(key);
    (FAIL_OK, uncertain)
}

#[allow(clippy::too_many_arguments)]
fn can_spawn_next(
    next: usize,
    n: usize,
    futs_len: usize,
    window: usize,
    failed: bool,
    breaker_closed: bool,
    draining: bool,
    closed: bool,
    now: Instant,
    deadline: Instant,
) -> bool {
    next < n
        && futs_len < window
        && !failed
        && breaker_closed
        && !closed
        && !draining
        && now < deadline
}

pub(crate) async fn run_get_job(inner: Arc<EngineInner>, job: GetJob) -> CompletionData {
    let job = Arc::new(job);
    let n = job.len();
    let mut outcomes = vec![FAIL_CANCELLED; n];
    let mut uncertain_flags = vec![false; n];
    let mut futs: FuturesUnordered<_> = FuturesUnordered::new();
    let mut next = 0usize;
    let mut failed = false;
    let window = inner.cfg.io.max_inflight_reads.max(1);
    let spawn_next = |futs: &mut FuturesUnordered<_>,
                      next: &mut usize,
                      inner: &Arc<EngineInner>,
                      job: &Arc<GetJob>| {
        let idx = *next;
        *next += 1;
        let inner2 = inner.clone();
        let job2 = job.clone();
        futs.push(async move {
            let (r, uncertain) = fetch_one(&inner2, &job2, idx).await;
            (idx, r, uncertain)
        });
    };
    while can_spawn_next(
        next,
        n,
        futs.len(),
        window,
        failed,
        inner.read_breaker_closed(),
        inner.draining.load(std::sync::atomic::Ordering::Relaxed),
        inner.closed.load(std::sync::atomic::Ordering::Relaxed),
        Instant::now(),
        job.deadline,
    ) {
        spawn_next(&mut futs, &mut next, &inner, &job);
    }
    while let Some((idx, r, uncertain)) = futs.next().await {
        outcomes[idx] = r;
        uncertain_flags[idx] = uncertain;
        if r != FAIL_OK {
            // R2-35: first non-OK result stops issuing new batches.
            failed = true;
        }
        while can_spawn_next(
            next,
            n,
            futs.len(),
            window,
            failed,
            inner.read_breaker_closed(),
            inner.draining.load(std::sync::atomic::Ordering::Relaxed),
            inner.closed.load(std::sync::atomic::Ordering::Relaxed),
            Instant::now(),
            job.deadline,
        ) {
            spawn_next(&mut futs, &mut next, &inner, &job);
        }
    }
    let mut ok = Vec::with_capacity(n);
    let mut ok_count = 0u64;
    for r in &outcomes {
        let is_ok = *r == FAIL_OK;
        ok.push(is_ok);
        if is_ok {
            ok_count += 1;
        }
    }
    let release_token = if uncertain_flags.iter().any(|&u| u) {
        inner.register_rdma_release()
    } else {
        0
    };
    CompletionData {
        job_id: job.job_id,
        ok,
        failures: outcomes,
        bytes: ok_count * inner.row_bytes as u64,
        seconds: job.submitted.elapsed().as_secs_f64(),
        finished_at: mono_finished_at(),
        release_token,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key_id_string;
    use kvs3_common::key::OffloadKey;

    #[test]
    fn body_hash_helper_is_stable() {
        let k = OffloadKey {
            block_hash: vec![1; 32],
            group_idx: 0,
        }
        .to_bytes();
        assert!(key_id_string(&k).is_some());
        assert_eq!(
            crate::with_key_id(&k, |s| s.to_string()).unwrap(),
            key_id_string(&k).unwrap()
        );
    }

    #[test]
    fn get_spec_borrows_stack_buffers_without_owned_strings() {
        let k = OffloadKey {
            block_hash: vec![2; 32],
            group_idx: 7,
        }
        .to_bytes();
        let mut kid_buf = [0u8; 176];
        let n = key_id_from_offload_into(&k, &mut kid_buf).unwrap();
        let kid = std::str::from_utf8(&kid_buf[..n]).unwrap();
        let ns = String::from("ns-borrowed");
        let spec = GetSpec {
            expected_len: 4096,
            ns_id: &ns,
            key_id: kid,
            parent: "-",
            mac_key: Some([3u8; 32]),
        };
        assert_eq!(spec.key_id.len(), n);
        assert_eq!(spec.ns_id, "ns-borrowed");
        assert_eq!(spec.parent, "-");
        assert_eq!(spec.mac_key, Some([3u8; 32]));
        // Borrowed fields must not outlive their storage; this test simply
        // proves the stack buffers are sufficient for canonical key ids.
        assert_eq!(n, 67);
    }

    #[test]
    fn parses_s3_error_code() {
        assert_eq!(
            s3_error_code(b"<Error><Code>NoSuchKey</Code></Error>").as_deref(),
            Some("NoSuchKey")
        );
        assert_eq!(s3_error_code(b"plain"), None);
    }

    #[test]
    fn spawn_gate_stops_on_failure_breaker_or_deadline() {
        let now = Instant::now();
        let deadline = now + Duration::from_secs(5);
        // Normal window has room.
        assert!(can_spawn_next(
            0, 4, 0, 8, false, true, false, false, now, deadline
        ));
        // First failure stops subsequent items.
        assert!(!can_spawn_next(
            1, 4, 0, 8, true, true, false, false, now, deadline
        ));
        // Open breaker stops subsequent items.
        assert!(!can_spawn_next(
            1, 4, 0, 8, false, false, false, false, now, deadline
        ));
        // Drained/closed/deadline/window-full stop.
        assert!(!can_spawn_next(
            1, 4, 0, 8, false, true, true, false, now, deadline
        ));
        assert!(!can_spawn_next(
            1, 4, 0, 8, false, true, false, true, now, deadline
        ));
        assert!(!can_spawn_next(
            1, 4, 0, 8, false, true, false, false, deadline, deadline
        ));
        assert!(!can_spawn_next(
            1, 4, 8, 8, false, true, false, false, now, deadline
        ));
        assert!(!can_spawn_next(
            4, 4, 0, 8, false, true, false, false, now, deadline
        ));
    }

    fn test_engine() -> crate::Engine {
        let cfg = r#"{"endpoints":["http://127.0.0.1:1"],"bucket":"kv-test-bucket","region":"us-east-1","catalog_url":"http://127.0.0.1:2","catalog_meta_bucket":"kvcat-meta","startup_probe":"warn","instance_id":"inst-1","namespace":{"model_fp":"aa","hash_algo":"sha256_cbor","weights_epoch":"static"},"io":{"threads":1,"max_inflight_reads":4,"max_inflight_puts":2,"get_timeout_ms":200,"put_timeout_ms":300,"link_bytes_per_s":1000000,"fleet_size":1},"breaker":{"error_rate":0.05,"p99_s":2.0,"open_s":30.0},"write_policy":{"static_rate_bytes_s":1000,"max_pending_bytes":1000000,"write_burst_bytes":1000000},"row_bytes":8,"tokens_per_chunk":1,"tp_size":1}"#;
        let ns = r#"{"ns_id":"ns-placeholder","fields":{"model_fp":"aa","hash_algo":"sha256_cbor","weights_epoch":"static"}}"#;
        crate::Engine::new(cfg, ns, 8).unwrap()
    }

    #[test]
    fn read_guard_finish_success_settles_once_and_drop_releases_inflight() {
        let engine = test_engine();
        let inner = engine.inner.clone();
        // Success path: one lock releases inflight and records window bytes.
        inner.budget.lock().unwrap().inflight_read_bytes = 8;
        {
            let mut g = ReadGuard {
                inner: inner.clone(),
                bytes: 8,
                settled: false,
            };
            g.finish_success(8);
            // Idempotent: a second call must not double-release/double-count.
            g.finish_success(8);
        }
        {
            let b = inner.budget.lock().unwrap();
            assert_eq!(b.inflight_read_bytes, 0);
            assert_eq!(b.window_bytes(), 8.0);
        }
        // Cancelled/error path: Drop releases inflight, window stays untouched.
        inner.budget.lock().unwrap().inflight_read_bytes = 8;
        {
            let _g = ReadGuard {
                inner: inner.clone(),
                bytes: 8,
                settled: false,
            };
        }
        {
            let b = inner.budget.lock().unwrap();
            assert_eq!(b.inflight_read_bytes, 0);
            assert_eq!(b.window_bytes(), 8.0);
        }
        // finish_success releases the reserved row bytes and records bytes.
        inner.budget.lock().unwrap().inflight_read_bytes = 16;
        {
            let mut g = ReadGuard {
                inner: inner.clone(),
                bytes: 8,
                settled: false,
            };
            g.finish_success(7);
        }
        {
            let b = inner.budget.lock().unwrap();
            assert_eq!(b.inflight_read_bytes, 8);
            assert_eq!(b.window_bytes(), 15.0);
        }
        inner.budget.lock().unwrap().inflight_read_bytes = 0;
    }
}
