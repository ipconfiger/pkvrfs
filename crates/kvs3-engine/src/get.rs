use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::stream::{FuturesUnordered, StreamExt};
use kvs3_common::key::key_id_from_offload_into;
use kvs3_common::key::object_key_from_offload;
use kvs3_common::key::object_key_from_offload_into;
use kvs3_common::proto::SegMapEntry;
use kvs3_common::s3::{GetSpec, IntoResponse, RangeRowTarget, RdmaHeaders, StoreError};
use kvs3_common::xxh3::kv_mac_hex_with_key;

use crate::config::{TransportMode, K_WAY};
use crate::{
    complete, get_kvcat, get_s3, mono_now_ms, refresh_s3_credentials, CompletionData, EngineInner,
    GetJob, JobKind, FAIL_CANCELLED, FAIL_CONFIG, FAIL_CORRUPT, FAIL_LOCAL, FAIL_NOT_FOUND,
    FAIL_OK, FAIL_TRANSIENT, KEY_COOLDOWN_DEFAULT_MS,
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
            let mut b = self.inner.budget.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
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
            let mut b = self.inner.budget.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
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

pub(crate) fn cooldown_key(inner: &Arc<EngineInner>, key: &[u8], reason: &str) {
    inner
        .presence
        .write()
        .unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        })
        .mark_cooldown_raw(key, mono_now_ms(), KEY_COOLDOWN_DEFAULT_MS, reason);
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
        let c = inner.prefetch.lock().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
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
    if inner.exec.bits.load(std::sync::atomic::Ordering::Acquire) & crate::read_exec::EXEC_FAILED
        != 0
    {
        return (FAIL_LOCAL, false);
    }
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
        let p = inner.presence.read().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
        p.in_cooldown_raw(key, now_ms)
    };
    if invalid_key {
        return (FAIL_LOCAL, false);
    }
    let region = match inner
        .slot_region
        .read()
        .unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        })
        .clone()
    {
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
            let mut b = inner.budget.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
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
        let ns = inner.ns.read().unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        });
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
        .unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        })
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
                inner
                    .breaker
                    .lock()
                    .unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    })
                    .record_success(now_s, elapsed);
                if inner
                    .presence
                    .read()
                    .unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    })
                    .has_cooldown_raw(key)
                {
                    inner
                        .presence
                        .write()
                        .unwrap_or_else(|e| {
                            kvs3_sync::lock::note_poison();
                            e.into_inner()
                        })
                        .clear_cooldown_raw(key);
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
                crate::logging::log_raw(format!(
                    "kvs3-engine: RDMA headers unavailable ({e}); using HTTP GET"
                ));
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
    let mut slot_guard = SlotClearOnFailure {
        buf: dst,
        keep: false,
    };
    let dst: &mut [u8] = &mut *slot_guard.buf;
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
            crate::logging::log_raw(format!(
                "kvs3-engine: GET status {} code '{}'; reloading credentials and retrying once",
                r.status, code
            ));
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
            inner
                .breaker
                .lock()
                .unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                })
                .record_error(now_s, elapsed);
            return (FAIL_TRANSIENT, uncertain);
        }
        Err(
            StoreError::Chunked | StoreError::MissingContentLength | StoreError::ShortBody { .. },
        ) => {
            inner.metrics.verify_fail("len");
            inner
                .breaker
                .lock()
                .unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                })
                .record_error(now_s, elapsed);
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
            inner
                .breaker
                .lock()
                .unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                })
                .record_error(now_s, elapsed);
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
                inner
                    .breaker
                    .lock()
                    .unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    })
                    .record_error(now_s, elapsed);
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
                inner
                    .breaker
                    .lock()
                    .unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    })
                    .record_error(now_s, elapsed);
                return (FAIL_TRANSIENT, uncertain);
            }
        }
    }
    if resp.status == 401 || resp.status == 403 {
        let code = s3_error_code(&resp.error_body).unwrap_or_default();
        inner.metrics.verify_fail("status");
        inner
            .breaker
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .record_error(now_s, elapsed);
        inner.record_config_error(&format!("GET status {} code {code}", resp.status));
        cooldown_key(inner, key, "403");
        return (FAIL_CONFIG, uncertain);
    }
    if resp.status != 200 {
        inner.metrics.verify_fail("status");
        inner
            .breaker
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .record_error(now_s, elapsed);
        if resp.status >= 500 || resp.status == 408 || resp.status == 429 {
            return (FAIL_TRANSIENT, uncertain);
        }
        inner.record_config_error(&format!("GET unexpected status {}", resp.status));
        return (FAIL_CONFIG, uncertain);
    }
    if resp.bytes_read != inner.row_bytes {
        inner.metrics.verify_fail("len");
        inner
            .breaker
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .record_error(now_s, elapsed);
        return (FAIL_TRANSIENT, uncertain);
    }
    if Instant::now() >= job.deadline {
        return (FAIL_CANCELLED, false);
    }
    inner
        .breaker
        .lock()
        .unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        })
        .record_success(now_s, elapsed);
    // Only take the global presence write lock when this key actually has a
    // cooldown entry; the common success path needs a read lock only.
    if inner
        .presence
        .read()
        .unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        })
        .has_cooldown_raw(key)
    {
        inner
            .presence
            .write()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .clear_cooldown_raw(key);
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
    slot_guard.keep = true;
    (FAIL_OK, uncertain)
}

/// Clears a destination slot whenever a GET row exits without success,
/// including partial-body failures, cancellation, or panic unwinding.
pub(crate) struct SlotClearOnFailure<'a> {
    pub(crate) buf: &'a mut [u8],
    pub(crate) keep: bool,
}

impl Drop for SlotClearOnFailure<'_> {
    fn drop(&mut self) {
        if !self.keep {
            self.buf.fill(0);
        }
    }
}

fn segment_reads_enabled(inner: &EngineInner) -> bool {
    inner.cfg.io.segment_max_chunks >= 2 && inner.cfg.rdma.resolved_mode == TransportMode::Http
}

#[derive(Clone)]
struct SegRow {
    idx: usize,
    kid: String,
    slot: i32,
    off: u64,
    xxh3: String,
    mac: String,
    durability: String,
}

struct SegSpan {
    seg: String,
    rows: Vec<SegRow>,
}

enum GetGroupTask {
    Legacy(usize),
    Span(Arc<SegSpan>),
}

fn span_fail(rows: &[SegRow], code: u8) -> Vec<(usize, u8, bool)> {
    rows.iter().map(|r| (r.idx, code, false)).collect()
}

fn build_segment_get_completion(
    inner: &Arc<EngineInner>,
    job: &Arc<GetJob>,
    outcomes: Vec<u8>,
    started: Instant,
) -> CompletionData {
    let mut ok = Vec::with_capacity(outcomes.len());
    let mut ok_count = 0u64;
    for r in &outcomes {
        let is_ok = *r == FAIL_OK;
        ok.push(is_ok);
        if is_ok {
            ok_count += 1;
        }
    }
    let deadline_hit = Instant::now() >= job.deadline;
    complete(
        JobKind::Load,
        job.job_id,
        job.submitted,
        Some(started),
        ok,
        outcomes,
        ok_count * inner.row_bytes as u64,
        deadline_hit,
        None,
        0,
    )
}

fn emit_seg_span(
    seg: &str,
    rows: Vec<SegRow>,
    spans: &mut Vec<Arc<SegSpan>>,
    idx_span: &mut HashMap<usize, usize>,
) {
    if rows.is_empty() {
        return;
    }
    let span_idx = spans.len();
    for r in &rows {
        idx_span.insert(r.idx, span_idx);
    }
    spans.push(Arc::new(SegSpan {
        seg: seg.to_string(),
        rows,
    }));
}

async fn fetch_segment_span(
    inner: Arc<EngineInner>,
    job: Arc<GetJob>,
    span: Arc<SegSpan>,
) -> Vec<(usize, u8, bool)> {
    let rows = &span.rows;
    if inner.closed.load(std::sync::atomic::Ordering::Relaxed)
        || inner.draining.load(std::sync::atomic::Ordering::Relaxed)
        || !inner.read_breaker_closed()
        || Instant::now() >= job.deadline
    {
        return span_fail(rows, FAIL_CANCELLED);
    }
    let region = match inner
        .slot_region
        .read()
        .unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        })
        .clone()
    {
        Some(r) => r,
        None => return span_fail(rows, FAIL_LOCAL),
    };
    let mut local_results: Vec<(usize, u8, bool)> = Vec::new();
    let mut target_indices: Vec<usize> = Vec::with_capacity(rows.len());
    let mut targets: Vec<RangeRowTarget<'_>> = Vec::with_capacity(rows.len());
    for (ri, row) in rows.iter().enumerate() {
        match unsafe { region.slot_mut(row.slot) } {
            Ok(dst) if dst.len() == inner.row_bytes => {
                target_indices.push(ri);
                targets.push(RangeRowTarget {
                    abs_off: row.off,
                    dst,
                });
            }
            _ => local_results.push((row.idx, FAIL_LOCAL, false)),
        }
    }
    if targets.is_empty() {
        return local_results;
    }
    if Instant::now() >= job.deadline {
        local_results.extend(
            target_indices
                .iter()
                .map(|&ri| (rows[ri].idx, FAIL_CANCELLED, false)),
        );
        return local_results;
    }
    let row_bytes = inner.row_bytes as u64;
    let start = rows[target_indices[0]].off;
    let last_off = rows[*target_indices.last().unwrap()].off;
    let end = match last_off
        .checked_add(row_bytes)
        .and_then(|e| e.checked_sub(1))
    {
        Some(e) => e,
        None => {
            local_results.extend(
                target_indices
                    .iter()
                    .map(|&ri| (rows[ri].idx, FAIL_TRANSIENT, false)),
            );
            return local_results;
        }
    };
    let span_bytes = end - start + 1;
    loop {
        if Instant::now() >= job.deadline {
            local_results.extend(
                target_indices
                    .iter()
                    .map(|&ri| (rows[ri].idx, FAIL_CANCELLED, false)),
            );
            return local_results;
        }
        let notified = inner.notify_budget.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let fits = {
            let mut b = inner.budget.lock().unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            });
            let qmax = b.q_max().max(span_bytes as f64);
            let fits = (b.inflight_read_bytes as f64) + (span_bytes as f64) <= qmax;
            if fits {
                b.inflight_read_bytes += span_bytes;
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
            local_results.extend(
                target_indices
                    .iter()
                    .map(|&ri| (rows[ri].idx, FAIL_CANCELLED, false)),
            );
            return local_results;
        }
        tokio::select! {
            _ = notified => {}
            _ = tokio::time::sleep(wait) => {}
        }
    }
    let mut read_guard = ReadGuard {
        inner: inner.clone(),
        bytes: span_bytes,
        settled: false,
    };
    let _permit = match tokio::time::timeout_at(job.deadline.into(), inner.get_sem.acquire()).await
    {
        Ok(Ok(p)) => p,
        _ => {
            local_results.extend(
                target_indices
                    .iter()
                    .map(|&ri| (rows[ri].idx, FAIL_CANCELLED, false)),
            );
            return local_results;
        }
    };
    if Instant::now() >= job.deadline {
        local_results.extend(
            target_indices
                .iter()
                .map(|&ri| (rows[ri].idx, FAIL_CANCELLED, false)),
        );
        return local_results;
    }
    let (s3, mac_key) = match inner.get_s3_and_mac_key() {
        Ok(v) => v,
        Err(e) => {
            inner.record_config_error(&format!("GET s3 unavailable: {e}"));
            local_results.extend(
                target_indices
                    .iter()
                    .map(|&ri| (rows[ri].idx, FAIL_CONFIG, false)),
            );
            return local_results;
        }
    };
    let ns_id = inner.current_ns_id();
    let first_row = &rows[target_indices[0]];
    let bucket = if first_row.durability == "temp" {
        inner
            .get_temp_bucket()
            .unwrap_or(inner.cfg.bucket.as_str())
            .to_string()
    } else {
        inner.cfg.bucket.clone()
    };
    let now = Instant::now();
    if now >= job.deadline {
        local_results.extend(
            target_indices
                .iter()
                .map(|&ri| (rows[ri].idx, FAIL_CANCELLED, false)),
        );
        return local_results;
    }
    let remaining = job.deadline.saturating_duration_since(now);
    let timeout = Duration::from_millis(inner.cfg.io.get_timeout_ms.max(1)).min(remaining);
    if timeout.is_zero() {
        local_results.extend(
            target_indices
                .iter()
                .map(|&ri| (rows[ri].idx, FAIL_CANCELLED, false)),
        );
        return local_results;
    }
    let target_rows = target_indices.len() as u64;
    inner.metrics.add_get_segment(target_rows);
    let req_start = Instant::now();
    let result = tokio::time::timeout(
        timeout,
        s3.get_range_into(&bucket, &span.seg, start, end, targets, timeout),
    )
    .await;
    let elapsed = req_start.elapsed().as_secs_f64();
    let now_s = mono_now_ms() as f64 / 1000.0;
    let res = match result {
        Ok(r) => r,
        Err(_) => Err(StoreError::Timeout("range get timeout".into())),
    };
    match res {
        Ok(resp)
            if (resp.status == 200 || resp.status == 206)
                && resp.row_bytes.len() == target_indices.len()
                && resp.row_xxh3.len() == target_indices.len() =>
        {
            if resp.range_ignored {
                inner.metrics.inc_get_seg_range_ignored();
            }
            if Instant::now() >= job.deadline {
                local_results.extend(
                    target_indices
                        .iter()
                        .map(|&ri| (rows[ri].idx, FAIL_CANCELLED, false)),
                );
                return local_results;
            }
            let mut out = local_results;
            let mut ok_bytes = 0u64;
            for (pos, &ri) in target_indices.iter().enumerate() {
                let row = &rows[ri];
                let key = job.key(row.idx);
                if resp.row_bytes[pos] != inner.row_bytes {
                    inner.metrics.verify_fail("len");
                    inner.mark_absent_raw_key(key, "len", true);
                    out.push((row.idx, FAIL_CORRUPT, false));
                    continue;
                }
                let digest = resp.row_xxh3[pos].as_str();
                if !digest.eq_ignore_ascii_case(&row.xxh3) {
                    inner.metrics.verify_fail("seg_xxh3");
                    inner.mark_absent_raw_key(key, "seg_xxh3", true);
                    out.push((row.idx, FAIL_CORRUPT, false));
                    continue;
                }
                // Fail closed whenever a MAC key is configured: an empty
                // row.mac is not a bypass. Report locally and cooldown the
                // key; never mark absent/corrupt or clear the whole cache.
                let mut mac_ok = true;
                if let Some(mk) = mac_key.as_ref() {
                    if row.mac.is_empty() {
                        mac_ok = false;
                    } else {
                        let expected = kv_mac_hex_with_key(mk, &ns_id, &row.kid, &row.xxh3);
                        if !expected.eq_ignore_ascii_case(&row.mac) {
                            mac_ok = false;
                        }
                    }
                }
                if !mac_ok {
                    inner.metrics.verify_fail("seg_mac");
                    cooldown_key(&inner, key, "seg_mac");
                    if let Ok(d) = unsafe { region.slot_mut(row.slot) } {
                        d.fill(0);
                    }
                    out.push((row.idx, FAIL_LOCAL, false));
                    continue;
                }
                let rb = inner.row_bytes as u64;
                inner.metrics.add_get_bytes(rb);
                inner.metrics.add_zero_copy_get(rb);
                inner.queue_access_raw(key);
                if inner
                    .presence
                    .read()
                    .unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    })
                    .has_cooldown_raw(key)
                {
                    inner
                        .presence
                        .write()
                        .unwrap_or_else(|e| {
                            kvs3_sync::lock::note_poison();
                            e.into_inner()
                        })
                        .clear_cooldown_raw(key);
                }
                ok_bytes += rb;
                out.push((row.idx, FAIL_OK, false));
            }
            inner
                .breaker
                .lock()
                .unwrap_or_else(|e| {
                    kvs3_sync::lock::note_poison();
                    e.into_inner()
                })
                .record_success(now_s, elapsed);
            read_guard.finish_success(ok_bytes);
            out
        }
        Ok(_) => {
            let deadline_expired = Instant::now() >= job.deadline;
            if !deadline_expired {
                inner
                    .breaker
                    .lock()
                    .unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    })
                    .record_error(now_s, elapsed);
            }
            let code = if deadline_expired {
                FAIL_CANCELLED
            } else {
                FAIL_TRANSIENT
            };
            let mut out = local_results;
            out.extend(target_indices.iter().map(|&ri| (rows[ri].idx, code, false)));
            out
        }
        Err(e) => {
            let mut out = local_results;
            if let StoreError::Status { status: 404, .. } = e {
                for &ri in &target_indices {
                    let row = &rows[ri];
                    inner.mark_absent_raw_key(job.key(row.idx), "404", false);
                    out.push((row.idx, FAIL_NOT_FOUND, false));
                }
                return out;
            }
            let deadline_expired = Instant::now() >= job.deadline;
            if !deadline_expired {
                inner
                    .breaker
                    .lock()
                    .unwrap_or_else(|e| {
                        kvs3_sync::lock::note_poison();
                        e.into_inner()
                    })
                    .record_error(now_s, elapsed);
            }
            let code = if deadline_expired {
                FAIL_CANCELLED
            } else {
                FAIL_TRANSIENT
            };
            out.extend(target_indices.iter().map(|&ri| (rows[ri].idx, code, false)));
            out
        }
    }
}

async fn run_get_group_task(
    task: GetGroupTask,
    inner: Arc<EngineInner>,
    job: Arc<GetJob>,
) -> Vec<(usize, u8, bool)> {
    match task {
        GetGroupTask::Legacy(idx) => {
            let (r, uncertain) = fetch_one(&inner, &job, idx).await;
            vec![(idx, r, uncertain)]
        }
        GetGroupTask::Span(span) => fetch_segment_span(inner, job, span).await,
    }
}

async fn run_get_job_segment(inner: Arc<EngineInner>, job: GetJob) -> CompletionData {
    let started = Instant::now();
    let job = Arc::new(job);
    let n = job.len();
    if n == 0 {
        return build_segment_get_completion(&inner, &job, Vec::new(), started);
    }
    if inner.closed.load(std::sync::atomic::Ordering::Relaxed)
        || inner.draining.load(std::sync::atomic::Ordering::Relaxed)
        || !inner.read_breaker_closed()
        || Instant::now() >= job.deadline
    {
        return build_segment_get_completion(&inner, &job, vec![FAIL_CANCELLED; n], started);
    }
    let mut outcomes = vec![FAIL_CANCELLED; n];
    let mut valid: Vec<(usize, String)> = Vec::new();
    for (idx, outcome) in outcomes.iter_mut().enumerate() {
        let mut kid_buf = [0u8; 176];
        let kid = key_id_from_offload_into(job.key(idx), &mut kid_buf)
            .ok()
            .and_then(|ln| std::str::from_utf8(&kid_buf[..ln]).ok())
            .map(str::to_string);
        match kid {
            Some(k) => valid.push((idx, k)),
            None => *outcome = FAIL_LOCAL,
        }
    }
    if valid.is_empty() {
        return build_segment_get_completion(&inner, &job, outcomes, started);
    }
    let ns_id = inner.current_ns_id();
    let mut segmap_failed = false;
    let entries: Vec<SegMapEntry> = match get_kvcat(&inner) {
        Ok(kvcat) => {
            let kids_req: Vec<String> = valid.iter().map(|(_, k)| k.clone()).collect();
            let wait = job.deadline.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                Err("timeout".to_string())
            } else {
                match tokio::time::timeout(wait, kvcat.segmap(&ns_id, &kids_req)).await {
                    Ok(r) => r,
                    Err(_) => Err("segmap timeout".to_string()),
                }
            }
        }
        Err(e) => Err(e),
    }
    .unwrap_or_else(|_e| {
        segmap_failed = true;
        Vec::new()
    });
    if segmap_failed {
        inner.metrics.inc_get_seg_map_fail();
        for &(idx, _) in &valid {
            outcomes[idx] = FAIL_TRANSIENT;
        }
        return build_segment_get_completion(&inner, &job, outcomes, started);
    }
    let requested: HashSet<&str> = valid.iter().map(|(_, k)| k.as_str()).collect();
    let mut seg_by_kid: HashMap<String, SegMapEntry> = HashMap::new();
    let seg_prefix = format!("seg/{ns_id}/");
    for e in entries {
        if e.seg.is_empty() || !requested.contains(e.key.as_str()) {
            continue;
        }
        if !seg_by_kid.contains_key(&e.key) {
            seg_by_kid.insert(e.key.clone(), e);
        }
    }
    let region_opt = inner
        .slot_region
        .read()
        .unwrap_or_else(|e| {
            kvs3_sync::lock::note_poison();
            e.into_inner()
        })
        .clone();
    let now_ms = mono_now_ms();
    let mut legacy_indices: Vec<usize> = Vec::new();
    let mut seg_rows_raw: Vec<(String, SegRow)> = Vec::new();
    for (idx, kid) in valid {
        let Some(entry) = seg_by_kid.get(&kid) else {
            legacy_indices.push(idx);
            continue;
        };
        let key = job.key(idx);
        if !entry.seg.starts_with(&seg_prefix) {
            // Segment placement must stay inside this namespace's prefix.
            inner.metrics.verify_fail("seg_ns");
            cooldown_key(&inner, key, "seg_ns");
            outcomes[idx] = FAIL_LOCAL;
            continue;
        }
        if inner
            .presence
            .read()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .in_cooldown_raw(key, now_ms)
        {
            outcomes[idx] = FAIL_LOCAL;
            continue;
        }
        let slot = job.slots.get(idx).copied().unwrap_or(-1);
        let region = match &region_opt {
            Some(r) => r,
            None => {
                outcomes[idx] = FAIL_LOCAL;
                continue;
            }
        };
        if region.slot_slice(slot).is_err() {
            outcomes[idx] = FAIL_LOCAL;
            continue;
        }
        if Instant::now() >= job.deadline {
            outcomes[idx] = FAIL_CANCELLED;
            continue;
        }
        let prefetch_take = inner
            .prefetch
            .lock()
            .unwrap_or_else(|e| {
                kvs3_sync::lock::note_poison();
                e.into_inner()
            })
            .take_ready(key, &ns_id, Instant::now());
        match prefetch_take {
            crate::PrefetchTake::Ready(data) => {
                let dst = match unsafe { region.slot_mut(slot) } {
                    Ok(d) => d,
                    Err(_) => {
                        outcomes[idx] = FAIL_LOCAL;
                        continue;
                    }
                };
                if dst.len() == data.len() {
                    dst.copy_from_slice(&data);
                    let now_s = mono_now_ms() as f64 / 1000.0;
                    inner
                        .breaker
                        .lock()
                        .unwrap_or_else(|e| {
                            kvs3_sync::lock::note_poison();
                            e.into_inner()
                        })
                        .record_success(now_s, 0.0);
                    if inner
                        .presence
                        .read()
                        .unwrap_or_else(|e| {
                            kvs3_sync::lock::note_poison();
                            e.into_inner()
                        })
                        .has_cooldown_raw(key)
                    {
                        inner
                            .presence
                            .write()
                            .unwrap_or_else(|e| {
                                kvs3_sync::lock::note_poison();
                                e.into_inner()
                            })
                            .clear_cooldown_raw(key);
                    }
                    let bytes = data.len() as u64;
                    inner.metrics.inc_prefetch_hit();
                    inner.metrics.add_get_bytes(bytes);
                    inner.queue_access_raw(key);
                    outcomes[idx] = FAIL_OK;
                    continue;
                }
                inner.metrics.inc_prefetch_drop();
            }
            crate::PrefetchTake::Discard => {
                inner.metrics.inc_prefetch_drop();
            }
            crate::PrefetchTake::InFlight | crate::PrefetchTake::Miss => {}
        }
        seg_rows_raw.push((
            entry.seg.clone(),
            SegRow {
                idx,
                kid,
                slot,
                off: entry.seg_off as u64,
                xxh3: entry.xxh3.clone(),
                mac: entry.mac.clone(),
                durability: entry.durability.clone(),
            },
        ));
    }
    let row_bytes = inner.row_bytes as u64;
    let mut seg_groups: HashMap<String, Vec<SegRow>> = HashMap::new();
    if row_bytes == 0 {
        for (_, row) in seg_rows_raw {
            outcomes[row.idx] = FAIL_LOCAL;
        }
    } else {
        for (seg, row) in seg_rows_raw {
            seg_groups.entry(seg).or_default().push(row);
        }
    }
    let mut seg_entries: Vec<(String, Vec<SegRow>)> = seg_groups.into_iter().collect();
    seg_entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut spans: Vec<Arc<SegSpan>> = Vec::new();
    let mut idx_span: HashMap<usize, usize> = HashMap::new();
    let max_gap = inner.cfg.io.segment_gap_max_rows as u64;
    for (seg, mut rows) in seg_entries {
        rows.sort_by_key(|r| (r.off, r.idx));
        let mut valid_rows: Vec<SegRow> = Vec::with_capacity(rows.len());
        let mut prev_end: Option<u64> = None;
        for r in rows {
            let end = match r.off.checked_add(row_bytes) {
                Some(e) => e,
                None => {
                    outcomes[r.idx] = FAIL_TRANSIENT;
                    continue;
                }
            };
            let aligned = r.off % row_bytes == 0;
            let overlap = prev_end.map(|pe| r.off < pe).unwrap_or(false);
            if !aligned || overlap {
                outcomes[r.idx] = FAIL_TRANSIENT;
                continue;
            }
            prev_end = Some(end);
            valid_rows.push(r);
        }
        let mut cur: Vec<SegRow> = Vec::new();
        let mut cur_slots: HashSet<i32> = HashSet::new();
        let mut cur_last_off: u64 = 0;
        for r in valid_rows {
            if cur.is_empty() {
                cur_last_off = r.off;
                cur_slots.insert(r.slot);
                cur.push(r);
                continue;
            }
            let prev_span_end = cur_last_off + row_bytes;
            let gap_bytes = r.off.saturating_sub(prev_span_end);
            let can_merge = gap_bytes % row_bytes == 0
                && gap_bytes / row_bytes <= max_gap
                && !cur_slots.contains(&r.slot);
            if can_merge {
                cur_last_off = r.off;
                cur_slots.insert(r.slot);
                cur.push(r);
            } else {
                let done = std::mem::take(&mut cur);
                cur_slots.clear();
                emit_seg_span(&seg, done, &mut spans, &mut idx_span);
                cur_last_off = r.off;
                cur_slots.insert(r.slot);
                cur.push(r);
            }
        }
        emit_seg_span(&seg, cur, &mut spans, &mut idx_span);
    }
    let legacy_set: HashSet<usize> = legacy_indices.into_iter().collect();
    let mut tasks: Vec<GetGroupTask> = Vec::new();
    let mut emitted_spans: HashSet<usize> = HashSet::new();
    for idx in 0..n {
        if legacy_set.contains(&idx) {
            tasks.push(GetGroupTask::Legacy(idx));
        }
        if let Some(&sid) = idx_span.get(&idx) {
            if emitted_spans.insert(sid) {
                tasks.push(GetGroupTask::Span(spans[sid].clone()));
            }
        }
    }
    let window = inner.cfg.io.max_inflight_reads.max(1);
    let mut tasks: Vec<Option<GetGroupTask>> = tasks.into_iter().map(Some).collect();
    let total = tasks.len();
    let mut futs: FuturesUnordered<_> = FuturesUnordered::new();
    let mut next = 0usize;
    let mut failed = false;
    let mut uncertain_flags = vec![false; n];
    while can_spawn_next(
        next,
        total,
        futs.len(),
        window,
        failed,
        inner.read_breaker_closed(),
        inner.draining.load(std::sync::atomic::Ordering::Relaxed),
        inner.closed.load(std::sync::atomic::Ordering::Relaxed),
        Instant::now(),
        job.deadline,
    ) {
        let task = tasks[next].take().expect("get task present");
        next += 1;
        let inner2 = inner.clone();
        let job2 = job.clone();
        futs.push(run_get_group_task(task, inner2, job2));
    }
    while let Some(results) = futs.next().await {
        for (idx, r, uncertain) in results {
            outcomes[idx] = r;
            uncertain_flags[idx] = uncertain;
            if r != FAIL_OK {
                failed = true;
            }
        }
        while can_spawn_next(
            next,
            total,
            futs.len(),
            window,
            failed,
            inner.read_breaker_closed(),
            inner.draining.load(std::sync::atomic::Ordering::Relaxed),
            inner.closed.load(std::sync::atomic::Ordering::Relaxed),
            Instant::now(),
            job.deadline,
        ) {
            let task = tasks[next].take().expect("get task present");
            next += 1;
            let inner2 = inner.clone();
            let job2 = job.clone();
            futs.push(run_get_group_task(task, inner2, job2));
        }
    }
    let release_token = if uncertain_flags.iter().any(|&u| u) {
        inner.register_rdma_release()
    } else {
        0
    };
    let mut ok = Vec::with_capacity(n);
    let mut ok_count = 0u64;
    for r in &outcomes {
        let is_ok = *r == FAIL_OK;
        ok.push(is_ok);
        if is_ok {
            ok_count += 1;
        }
    }
    let deadline_hit = Instant::now() >= job.deadline;
    complete(
        JobKind::Load,
        job.job_id,
        job.submitted,
        Some(started),
        ok,
        outcomes,
        ok_count * inner.row_bytes as u64,
        deadline_hit,
        None,
        release_token,
    )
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
    if segment_reads_enabled(&inner) {
        return run_get_job_segment(inner, job).await;
    }
    let started = Instant::now();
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
    let deadline_hit = Instant::now() >= job.deadline;
    complete(
        JobKind::Load,
        job.job_id,
        job.submitted,
        Some(started),
        ok,
        outcomes,
        ok_count * inner.row_bytes as u64,
        deadline_hit,
        None,
        release_token,
    )
}

#[cfg(test)]
#[path = "tests/get.rs"]
mod tests;
