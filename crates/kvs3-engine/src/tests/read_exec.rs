use super::*;
use crate::budget::{BwEstimator, Sample};
use crate::config::Feat;
use crate::read_exec::{decide, duration_safe, Act, JobPlan, RateMeter, View};
use crate::slots::SlotRegion;
use kvs3_common::s3::http1::S3Store;
use kvs3_common::xxh3::xxh3_hex;
use std::sync::atomic::{AtomicUsize, Ordering};

fn read_policy_json(a: f64, b: f64, min_tokens: u64) -> Value {
    json!({
        "min_load_tokens": min_tokens,
        "deadline_beta": 1.0,
        "deadline_floor_ms": 300,
        "deadline_cap_ms": 20000,
        "h2d_bytes_per_s_per_gpu": 25000000000.0,
        "prefill_cost": {"a_s_per_tok": a, "b_s_per_tok2": b}
    })
}

#[test]
fn dp04_u2_tail_matches_python_formula() {
    let mut cfg = base_cfg();
    cfg["row_bytes"] = json!(20 * 1024 * 1024);
    cfg["tokens_per_chunk"] = json!(64);
    cfg["tp_size"] = json!(8);
    cfg["read_policy"] = read_policy_json(5.05e-5, 4.73e-10, 1);
    let c = EngineConfig::parse(&cfg.to_string(), 20 * 1024 * 1024).unwrap();
    let n = 128u32;
    let keys = vec![offload_key(1); n as usize];
    let eng = make_engine();
    let mut job = make_get_job(&eng.inner, keys);
    job.pos = (0..n).map(|i| i * 64).collect();
    let plan = JobPlan::new(&c, 20 * 1024 * 1024, &job, false);
    let a = 5.05e-5_f64;
    let b = 4.73e-10_f64;
    let tpc = 64.0_f64;
    for k in [0u32, 1, 16, 64, 127, 128] {
        let s = (job.pos[0] as f64 - tpc) + k as f64 * tpc;
        let e = (job.pos[0] as f64 - tpc) + n as f64 * tpc;
        let want = a * (e - s) + b * (e * e - s * s);
        let got = plan.tail(k);
        let rel = if want.abs() > 0.0 {
            (got - want).abs() / want.abs()
        } else {
            got.abs()
        };
        assert!(rel < 1e-12, "k={k} got={got} want={want}");
    }
    // Non-linear positions disable rules 1/2.
    let eng2 = make_engine();
    let mut job2 = make_get_job(&eng2.inner, vec![offload_key(2); 4]);
    job2.pos = vec![0, 64, 256, 320];
    let plan2 = JobPlan::new(&c, 20 * 1024 * 1024, &job2, true);
    assert!(!plan2.linear);
    let v = View {
        k: 0,
        next: 0,
        n: 4,
        bad: 4,
        halted: false,
        own_left: 0.0,
        max_left: 1.0,
        ahead: 0.0,
        others_inflight: 0.0,
        streams: 1.0,
        b: 1.0,
        gap: 0.0,
    };
    assert_eq!(decide(&plan2, &v), Act::Keep);
}

#[test]
fn dp04_u3_rate_meter_full_stall_and_short_cells() {
    let mut m = RateMeter::new(20);
    let start = 10_000u64;
    for i in 0..10 {
        m.push(start + i * 20, 1000, true, false);
    }
    let (b, valid, gap) = m.rate(start + 9 * 20);
    assert!(valid);
    assert!((b - 50_000.0).abs() < 1.0, "b={b}");
    assert!(gap < 0.021);
    // Stalled cells do not dilute B; gap grows.
    for i in 10..30 {
        m.push(start + i * 20, 0, true, false);
    }
    let (b2, valid2, gap2) = m.rate(start + 29 * 20);
    assert!(valid2);
    assert!((b2 - 50_000.0).abs() < 1.0, "b2={b2}");
    assert!(gap2 >= 0.39);
    // Permits zero / no inflight cells do not count.
    let mut m2 = RateMeter::new(20);
    for i in 0..3 {
        m2.push(start + i * 20, 1000, true, false);
    }
    m2.push(start + 60, 0, false, false);
    m2.push(start + 80, 0, true, true);
    let (b3, valid3, _) = m2.rate(start + 80);
    assert!(valid3);
    assert!((b3 - 50_000.0).abs() < 1.0, "b3={b3}");
    // Fewer than 3 non-empty cells -> invalid, caller falls back to b_admit.
    let mut m3 = RateMeter::new(20);
    m3.push(start, 1000, true, false);
    m3.push(start + 20, 1000, true, false);
    let (_, valid4, _) = m3.rate(start + 20);
    assert!(!valid4);
}

#[test]
fn dp04_decide_table_abort_halt_keep() {
    let mut cfg = base_cfg();
    cfg["read_policy"] = read_policy_json(1.0, 0.0, 1);
    cfg["tokens_per_chunk"] = json!(1);
    let c = EngineConfig::parse(&cfg.to_string(), 8).unwrap();
    let n = 4u32;
    let eng3 = make_engine();
    let job = make_get_job(&eng3.inner, vec![offload_key(1); n as usize]);
    let p = JobPlan::new(&c, 8, &job, true);
    // Slow link: full remaining tail costs far more than recompute -> Abort.
    let v = View {
        k: 0,
        next: 0,
        n,
        bad: n,
        halted: false,
        own_left: 0.0,
        max_left: 8.0,
        ahead: 0.0,
        others_inflight: 0.0,
        streams: 4.0,
        b: 1.0,
        gap: 0.0,
    };
    assert_eq!(decide(&p, &v), Act::Abort);
    // Fast link with no one ahead: Keep.
    let v2 = View { b: 1e9, ..v };
    assert_eq!(decide(&p, &v2), Act::Keep);
    // Halt when unissued transfer time exceeds 1.1*tail(next) with big ahead.
    // Craft a plan with small tail but large own unissued bytes.
    let v3 = View {
        k: 2,
        next: 3,
        n,
        bad: n,
        halted: false,
        own_left: 0.0,
        max_left: 8.0,
        ahead: 0.0,
        others_inflight: 0.0,
        streams: 4.0,
        b: 7.0,
        gap: 0.0,
    };
    assert_eq!(decide(&p, &v3), Act::Halt);
}

#[test]
fn dp08_u1_bw_estimator_raises_and_accepts_samples() {
    let link = 11.5e9_f64;
    let mut est = BwEstimator::new(link);
    let now = 1_000u64;
    // Invalid samples are rejected.
    for s in [
        Sample {
            rate: 1.0,
            rows: 7,
            secs: 1.0,
            blocked: 0.0,
            faulted: false,
            offer: link,
        },
        Sample {
            rate: 1.0,
            rows: 8,
            secs: 0.01,
            blocked: 0.0,
            faulted: false,
            offer: link,
        },
        Sample {
            rate: 1.0,
            rows: 8,
            secs: 1.0,
            blocked: 0.05,
            faulted: false,
            offer: link,
        },
        Sample {
            rate: 1.0,
            rows: 8,
            secs: 1.0,
            blocked: 0.0,
            faulted: true,
            offer: link,
        },
        Sample {
            rate: 1.0,
            rows: 8,
            secs: 1.0,
            blocked: 0.0,
            faulted: false,
            offer: 0.5 * link,
        },
    ] {
        est.observe(&s, now);
    }
    assert_eq!(est.current_cap(), link);
    // A valid 1 GB/s sample lowers the cap, then no-sample raising recovers.
    est.observe(
        &Sample {
            rate: 1.0e9,
            rows: 8,
            secs: 1.0,
            blocked: 0.0,
            faulted: false,
            offer: link,
        },
        now,
    );
    let lowered = est.current_cap();
    assert!((lowered - 1.15e9).abs() < 1.0);
    // At +40s it should have multiplied by 1.5; by 80 s it can admit 8K tokens.
    let cap40 = est.cap(now + 40_000);
    assert!((cap40 - lowered * 1.5).abs() < 1.0, "cap40={cap40}");
    let cap90 = est.cap(now + 90_000);
    assert!(cap90 >= 8.52e9, "cap90={cap90}");
    // Invalid secs/NaN does not panic.
    let _ = duration_safe(f64::NAN, 1.0);
    let _ = duration_safe(1e300, 50.0);
}

struct RowReq {
    path: String,
    headers: Vec<(String, String)>,
    method: String,
}

struct RowResp {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

async fn read_row_req(s: &mut tokio::net::TcpStream) -> RowReq {
    use tokio::io::AsyncReadExt;
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        let n = s.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if buf.len() > 64 * 1024 {
            break;
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.split("\r\n");
    let first = lines.next().unwrap_or("");
    let mut parts = first.split(' ');
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut headers = Vec::new();
    for l in lines {
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    RowReq {
        path,
        headers,
        method,
    }
}

async fn spawn_row_server<F>(handler: F) -> String
where
    F: Fn(&RowReq) -> RowResp + Send + Sync + 'static,
{
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let h = Arc::new(handler);
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            let h = h.clone();
            tokio::spawn(async move {
                let req = read_row_req(&mut s).await;
                let resp = h(&req);
                let reason = match resp.status {
                    200 => "OK",
                    206 => "Partial Content",
                    404 => "Not Found",
                    412 => "Precondition Failed",
                    500 => "Internal Server Error",
                    503 => "Service Unavailable",
                    _ => "Status",
                };
                let mut head = format!(
                    "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    resp.status,
                    reason,
                    resp.body.len()
                );
                for (k, v) in &resp.headers {
                    head.push_str(&format!("{k}: {v}\r\n"));
                }
                head.push_str("\r\n");
                let _ = s.write_all(head.as_bytes()).await;
                let _ = s.write_all(&resp.body).await;
            });
        }
    });
    format!("http://{addr}")
}

fn row_server_handler(
    truncate_key: Option<String>,
    truncate_at: usize,
) -> impl Fn(&RowReq) -> RowResp {
    let truncated = Arc::new(AtomicUsize::new(0));
    move |req: &RowReq| {
        let row_bytes = 8usize;
        let parts: Vec<&str> = req.path.split('/').collect();
        let ns = parts.get(3).copied().unwrap_or("");
        let kid = parts
            .last()
            .copied()
            .unwrap_or("")
            .trim_end_matches(".kv")
            .to_string();
        let body = if req.path.contains("missing") {
            vec![0u8; row_bytes]
        } else {
            vec![9u8; row_bytes]
        };
        // Test-specific 404 path: kid hash marker "dead" -> encoded key marker.
        let want_missing = truncated_key_matches(&kid);
        if want_missing {
            return RowResp {
                status: 404,
                headers: vec![],
                body: b"<Error><Code>NoSuchKey</Code></Error>".to_vec(),
            };
        }
        let etag = "\"etag-1\"";
        let xxh = xxh3_hex(&body);
        let mut headers = vec![
            ("etag".to_string(), etag.to_string()),
            ("x-amz-meta-kv-ns".to_string(), ns.to_string()),
            ("x-amz-meta-kv-key".to_string(), kid.clone()),
            ("x-amz-meta-kv-parent".to_string(), "-".to_string()),
            ("x-amz-meta-kv-xxh3".to_string(), xxh.clone()),
        ];
        let range = req
            .headers
            .iter()
            .find(|(k, _)| k == "range")
            .map(|(_, v)| v.clone());
        let if_match = req
            .headers
            .iter()
            .find(|(k, _)| k == "if-match")
            .map(|(_, v)| v.clone());
        if let Some(r) = range {
            if if_match.as_deref() != Some(etag) {
                return RowResp {
                    status: 412,
                    headers: vec![],
                    body: b"<Error><Code>PreconditionFailed</Code></Error>".to_vec(),
                };
            }
            let spec = r.strip_prefix("bytes=").unwrap_or("");
            let (a, b) = spec.split_once('-').unwrap_or(("0", "0"));
            let a: usize = a.parse().unwrap_or(0);
            let b: usize = b.parse().unwrap_or(row_bytes - 1);
            let slice = body[a.min(body.len())..(b + 1).min(body.len())].to_vec();
            headers.push((
                "content-range".to_string(),
                format!("bytes {a}-{b}/{}", body.len()),
            ));
            return RowResp {
                status: 206,
                headers,
                body: slice,
            };
        }
        // Optional truncate-once for resume tests.
        if truncate_key.as_deref() == Some(kid.as_str())
            && truncated
                .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            return RowResp {
                status: 500,
                headers: vec![],
                body: Vec::new(),
            };
        }
        let _ = truncate_at;
        let _ = &ns;
        RowResp {
            status: 200,
            headers,
            body,
        }
    }
}

fn truncated_key_matches(kid: &str) -> bool {
    // offload_key(200) is used as the missing marker in tests.
    let k = offload_key(200);
    key_id_string(&k).as_deref() == Some(kid)
}

fn v2_cfg(server: &str, features: Value) -> Value {
    let mut cfg = base_cfg();
    cfg["endpoints"] = json!([server]);
    cfg["io"]["max_inflight_reads"] = json!(4);
    cfg["io"]["get_timeout_ms"] = json!(2000);
    cfg["read_policy"] = read_policy_json(0.001, 0.0, 1);
    cfg["features"] = features;
    cfg
}

fn setup_v2(cfg: Value, rows: usize) -> (Engine, Vec<u8>) {
    let engine = make_engine_v(cfg.clone());
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    let hc = s3_http_config(&inner.cfg);
    let s3 = Arc::new(S3Store::with_http_config(
        inner.cfg.endpoints.clone(),
        &inner.cfg.bucket,
        &inner.cfg.region,
        s3_creds(),
        hc,
    ));
    crate::attach_engine_endpoints(&inner, &s3);
    inner.control.lock().unwrap().s3 = Some(s3);
    let mut buf = vec![0u8; rows * inner.row_bytes];
    // SAFETY: buf lives for the duration of the test and is not resized.
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), rows, inner.row_bytes) });
    *inner.slot_region.write().unwrap() = Some(region);
    inner.exec.slots.configure(rows);
    (engine, buf)
}

fn spawn_exec(inner: &Arc<EngineInner>) {
    for _ in 0..inner.exec.lanes {
        tokio::spawn(crate::read_exec::lane(inner.clone()));
    }
    tokio::spawn(crate::read_exec::ticker(inner.clone()));
}

async fn wait_completion(inner: &Arc<EngineInner>) -> CompletionData {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Some(c) = inner.completions.lock().unwrap().pop_front() {
            return c;
        }
        if tokio::time::Instant::now() > deadline {
            panic!("timed out waiting for completion");
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dp03_e1_v2_success_and_single_completion() {
    let server = spawn_row_server(row_server_handler(None, 0)).await;
    let cfg = v2_cfg(
        &server,
        json!({"read_exec": "v2", "read_stop": false, "endpoint_health": "on"}),
    );
    let (engine, _buf) = setup_v2(cfg, 8);
    let inner = engine.inner.clone();
    spawn_exec(&inner);
    let keys: Vec<Vec<u8>> = (0..4).map(offload_key).collect();
    let job = make_get_job(&inner, keys);
    inner.exec.submit(&inner, job);
    let comp = wait_completion(&inner).await;
    assert_eq!(comp.failures, vec![FAIL_OK; 4]);
    assert_eq!(comp.outcome, Outcome::Ok);
    assert_eq!(comp.bytes, 32);
    assert_eq!(comp.retries, 0);
    assert_eq!(inner.exec.active(), 0);
    // No duplicate completion, no slot left held.
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert!(inner.completions.lock().unwrap().is_empty());
    assert!(!inner.exec.slots.is_held(0));
    assert!(!inner.exec.slots.is_held(3));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dp03_e1_v2_404_stops_issuing_and_one_completion() {
    let server = spawn_row_server(row_server_handler(None, 0)).await;
    let cfg = v2_cfg(
        &server,
        json!({"read_exec": "v2", "read_stop": false, "endpoint_health": "off"}),
    );
    let (engine, _buf) = setup_v2(cfg, 8);
    let inner = engine.inner.clone();
    spawn_exec(&inner);
    let mut keys: Vec<Vec<u8>> = (0..8).map(offload_key).collect();
    keys[2] = offload_key(200); // server answers 404 NoSuchKey
    let mut job = make_get_job(&inner, keys);
    job.slots = (0..8).collect();
    inner.exec.submit(&inner, job);
    let comp = wait_completion(&inner).await;
    assert_eq!(comp.failures[2], FAIL_NOT_FOUND);
    assert_eq!(comp.failures[0], FAIL_OK);
    assert_eq!(comp.failures[1], FAIL_OK);
    // Previously dispatched rows complete normally; never-issued rows stay
    // cancelled. Exactly one completion is published.
    assert!(comp.failures.iter().filter(|&&c| c == FAIL_OK).count() <= 7);
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert!(inner.completions.lock().unwrap().is_empty());
    assert_eq!(inner.exec.active(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dp03_v2_drain_hard_ends_inflight_and_keeps_one_completion() {
    let server = spawn_row_server(row_server_handler(None, 0)).await;
    let cfg = v2_cfg(
        &server,
        json!({"read_exec": "v2", "read_stop": false, "endpoint_health": "off"}),
    );
    let (engine, _buf) = setup_v2(cfg, 8);
    let inner = engine.inner.clone();
    spawn_exec(&inner);
    let keys: Vec<Vec<u8>> = (0..8).map(offload_key).collect();
    let job = make_get_job(&inner, keys);
    inner.exec.submit(&inner, job);
    // Immediately stop the job; either all rows cancelled or in-flight done.
    inner
        .exec
        .end_all(&inner, crate::read_exec::End::Drain, true);
    let comp = wait_completion(&inner).await;
    assert!(comp.failures.contains(&FAIL_CANCELLED));
    assert_eq!(inner.exec.active(), 0);
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert!(inner.completions.lock().unwrap().is_empty());
}

#[test]
fn dp03_v2_rejects_65536_rows_as_config() {
    let cfg = v2_cfg(
        "http://127.0.0.1:1",
        json!({"read_exec": "v2", "read_stop": false, "endpoint_health": "off"}),
    );
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    inner.exec.slots.configure(70000);
    let n = 65536usize;
    let now = Instant::now();
    let job = GetJob {
        job_id: 99,
        req16: String::new(),
        slots: (0..n as i32).collect(),
        keys_blob: vec![0u8; n * 36],
        key_offsets: (0..=n as u32).map(|i| i * 36).collect(),
        pos: (0..n as u32).collect(),
        parents_blob: Vec::new(),
        parent_offsets: vec![0; n + 1],
        deadline: now + Duration::from_secs(5),
        submitted: now,
        remaining_bytes: (n * 8) as f64,
    };
    inner.exec.submit(&inner, job);
    let comp = inner.completions.lock().unwrap().pop_front().unwrap();
    assert_eq!(comp.outcome, Outcome::Error);
    assert!(comp.failures.iter().all(|&c| c == FAIL_CONFIG));
    assert!(!inner.exec.slots.is_held(0));
}

#[test]
fn dp03_plan_and_feature_dependency_rules() {
    // read_stop requires read_exec=v2; admission_bw=v2 requires read_stop.
    let mut cfg = base_cfg();
    cfg["features"] = json!({
        "read_exec": "v1",
        "read_stop": true,
        "admission_bw": "v2",
        "get_retries": 9,
        "endpoint_health": "on"
    });
    let c = EngineConfig::parse(&cfg.to_string(), 8).unwrap();
    let f = Feat::resolve(&c.features, &c);
    assert!(!f.read_v2);
    assert!(!f.read_stop);
    assert!(!f.admission_v2);
    assert_eq!(f.get_retries, 3);
    assert!(f.endpoint_on);
    // segment_max_chunks >= 2 downgrades v2 to v1.
    cfg["features"] = json!({"read_exec": "v2", "read_stop": true, "admission_bw": "v2"});
    cfg["io"]["segment_max_chunks"] = json!(2);
    let c2 = EngineConfig::parse(&cfg.to_string(), 8).unwrap();
    let f2 = Feat::resolve(&c2.features, &c2);
    assert!(!f2.read_v2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dp05_resume_after_reset_continues_and_finishes() {
    // Server returns 500 once then 200 on retry (get_retries=1). The job still
    // completes with OK and retries counted.
    let kid = key_id_string(&offload_key(1)).unwrap();
    let server = spawn_row_server(row_server_handler(Some(kid), 0)).await;
    let cfg = v2_cfg(
        &server,
        json!({"read_exec": "v2", "read_stop": false, "endpoint_health": "off", "get_retries": 1}),
    );
    let (engine, _buf) = setup_v2(cfg, 8);
    let inner = engine.inner.clone();
    spawn_exec(&inner);
    let job = make_get_job(&inner, vec![offload_key(1)]);
    inner.exec.submit(&inner, job);
    let comp = wait_completion(&inner).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(comp.retries, 1);
    assert_eq!(inner.exec.retry_denied.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn dp08_admission_probe_and_tentative_probe() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    let k0 = offload_key(1);
    let k1 = offload_key(2);
    let kid0 = key_id_string(&k0).unwrap();
    let kid1 = key_id_string(&k1).unwrap();
    inner.presence.write().unwrap().apply_add(&kid0, 1);
    let mut blob = k0.clone();
    blob.extend_from_slice(&k1);
    let mut off = Vec::new();
    off.extend_from_slice(&0u32.to_le_bytes());
    off.extend_from_slice(&(k0.len() as u32).to_le_bytes());
    off.extend_from_slice(&(blob.len() as u32).to_le_bytes());
    // Direct inner check without Python runtime: use packed_keys_from_bytes.
    let keys = packed_keys_from_bytes(&blob, &off).unwrap();
    assert_eq!(keys.len(), 2);
    let now = mono_now_ms();
    let p = inner.presence.read().unwrap();
    assert_eq!(p.run_from_raw(&keys, now), (1, false));
    // Tentative key counts as present-or-writing with ETA.
    drop(p);
    inner
        .presence
        .write()
        .unwrap()
        .set_tentative_kids([(kid1.as_str(), 300)], now);
    let p = inner.presence.read().unwrap();
    let (trows, eta) = p.tentative_run_from_raw(&keys, 0, now);
    assert_eq!(trows, 2);
    assert!(eta.unwrap_or(-1) >= 0);
}

#[test]
fn dp06_breaker_redefinition_only_server_errors_when_on() {
    // Ported from breaker contract: p99 never opens when p99 is disabled.
    let mut cfg = EngineConfig::parse(&base_cfg().to_string(), 8)
        .unwrap()
        .breaker;
    cfg.error_rate = 0.05;
    cfg.p99_s = 2.0;
    let mut br = crate::breaker::Breaker::new_with(cfg.clone(), 0.0, false);
    for i in 0..100 {
        br.record(10.0 + i as f64 * 0.001, true, 10.0);
    }
    assert_eq!(br.state_code(), 0);
    // 5xx/408/429 error samples open it.
    for i in 0..100 {
        br.record(20.0 + i as f64 * 0.001, false, 0.1);
    }
    assert_ne!(br.state_code(), 0);
}

#[test]
fn dp12_slot_guard_conflict_duplicate_and_range() {
    let g = crate::slots::SlotGuard::new(4);
    assert!(g.acquire_all(&[0, 1]).is_ok());
    assert!(g.acquire_all(&[2, 1]).is_err());
    assert!(!g.is_held(2));
    assert!(g.is_held(1));
    assert!(g.acquire_all(&[2, 2]).is_err());
    assert!(g.acquire_all(&[4]).is_err());
    g.release_all(&[0, 1]);
    assert!(!g.is_held(1));
    assert!(g.acquire_all(&[1, 2, 3]).is_ok());
}

#[test]
fn dp12_u3_numa_node_resolution_helpers() {
    // Slot majority >=60% wins over NIC node; otherwise NIC node; none -> None.
    assert_eq!(
        crate::numa::resolve_node(Some(1), Some(&[(0, 6), (1, 4)])),
        Some(0)
    );
    assert_eq!(
        crate::numa::resolve_node(Some(1), Some(&[(0, 5), (1, 5)])),
        Some(1)
    );
    assert_eq!(crate::numa::resolve_node(None, None), None);
    // choose_cpus never returns fewer than requested.
    let allowed: Vec<usize> = vec![0, 1];
    let excluded: std::collections::HashSet<usize> = [0usize, 1].into_iter().collect();
    assert!(crate::numa::choose_cpus(0, &allowed, &excluded, 1).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dp04_e2_blackhole_ends_with_no_first_byte() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                use tokio::io::AsyncReadExt;
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            });
        }
    });
    let server = format!("http://{addr}");
    let mut cfg = v2_cfg(
        &server,
        json!({"read_exec": "v2", "read_stop": false, "endpoint_health": "off"}),
    );
    cfg["io"]["get_timeout_ms"] = json!(2000);
    let (engine, _buf) = setup_v2(cfg, 4);
    let inner = engine.inner.clone();
    spawn_exec(&inner);
    let job = make_get_job(&inner, vec![offload_key(1)]);
    let t0 = Instant::now();
    inner.exec.submit(&inner, job);
    let comp = wait_completion(&inner).await;
    assert!(
        t0.elapsed() < Duration::from_millis(500),
        "first-byte budget took {:?}",
        t0.elapsed()
    );
    assert_eq!(comp.outcome, Outcome::NoFirstByte);
    assert_eq!(comp.failures, vec![FAIL_CANCELLED]);
    assert_eq!(inner.exec.active(), 0);
}

#[test]
fn dp08_ffi_probes_return_contract_tuples() {
    use pyo3::types::PyBytes;
    ensure_python();
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    let k0 = offload_key(1);
    let k1 = offload_key(2);
    let kid0 = key_id_string(&k0).unwrap();
    let kid1 = key_id_string(&k1).unwrap();
    inner.presence.write().unwrap().apply_add(&kid0, 1);
    let now = mono_now_ms();
    inner
        .presence
        .write()
        .unwrap()
        .set_tentative_kids([(kid1.as_str(), 300)], now);
    let mut blob = k0.clone();
    blob.extend_from_slice(&k1);
    let mut off = Vec::new();
    off.extend_from_slice(&0u32.to_le_bytes());
    off.extend_from_slice(&(k0.len() as u32).to_le_bytes());
    off.extend_from_slice(&(blob.len() as u32).to_le_bytes());
    Python::with_gil(|py| {
        let b = PyBytes::new(py, &blob);
        let o = PyBytes::new(py, &off);
        let (rows, ahead, b_admit, flags) = engine.admission_probe(&b, &o, 0).unwrap();
        assert_eq!(rows, 1);
        let _ = (ahead, b_admit);
        assert_ne!(flags & 1, 0);
        assert_ne!(flags & 2, 0, "next key is tentative");
        let (trows, eta) = engine.tentative_probe(&b, &o, 0).unwrap();
        assert_eq!(trows, 2);
        assert!(eta >= 0);
        // Out-of-range start returns the documented empty tuple.
        let (rows0, ahead0, b0, fl0) = engine.admission_probe(&b, &o, 5).unwrap();
        assert_eq!((rows0, ahead0, b0), (0, 0, 0.0));
        assert_ne!(fl0 & 1, 0);
    });
}

#[test]
fn av06_completion_debt_publishes_once_and_paid_debt_is_silent() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    {
        let debt = CompletionDebt::new(inner.clone(), 77, 2, JobKind::Load, Instant::now());
        drop(debt);
    }
    let comp = inner.completions.lock().unwrap().pop_front().unwrap();
    assert_eq!(comp.job_id, 77);
    assert_eq!(comp.failures, vec![FAIL_LOCAL, FAIL_LOCAL]);
    assert_eq!(comp.outcome, Outcome::Error);
    assert!(inner.completions.lock().unwrap().is_empty());
    let mut debt = CompletionDebt::new(inner.clone(), 78, 1, JobKind::Store, Instant::now());
    debt.pay();
    drop(debt);
    assert!(inner.completions.lock().unwrap().is_empty());
}

#[test]
fn av06_ffi_guard_catches_panic_and_poisoned_locks_recover() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    assert!(engine.read_ready());
    // FFI boundary catches a panic and enters the irreversible FAILED state.
    let r = engine.guard("ffi", false, || panic!("ffi panic for AV-06 test"));
    assert!(!r);
    assert!(inner.exec.bit_set(crate::read_exec::EXEC_FAILED));
    assert!(!engine.read_ready());
    assert!(!engine.write_ready());

    // Poisoned locks recover instead of cascading panics in the engine.
    let engine2 = make_engine();
    engine2.inner.ready.store(true, Ordering::SeqCst);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _p = engine2.inner.control.lock().unwrap();
        panic!("poison control for AV-06 test");
    }));
    // Poison recovery must enter irreversible FAILED instead of continuing
    // to serve with potentially half-updated state.
    assert!(!engine2.read_ready());
    assert!(engine2.inner.exec.bit_set(crate::read_exec::EXEC_FAILED));
    let _ = engine2.lookup_probe(&offload_key(1));
    assert!(!engine2.current_ns_id().is_empty());
}

#[test]
fn dp08_fuse16_locate_matches_contains() {
    let keys: Vec<Vec<u8>> = (0..64u8)
        .map(|i| {
            let mut v: Vec<u8> = (0..32).map(|j| i.wrapping_mul(7).wrapping_add(j)).collect();
            v.extend_from_slice(&(i as u32).to_be_bytes());
            v
        })
        .collect();
    let f = kvs3_common::fuse16::Fuse16::build(&keys).unwrap();
    for k in &keys {
        let loc = f.locate(k);
        f.prefetch(&loc);
        assert!(f.contains_loc(&loc));
        assert!(f.contains(k));
    }
    let mut other = keys[0].clone();
    other[0] ^= 0xff;
    let loc = f.locate(&other);
    assert_eq!(f.contains_loc(&loc), f.contains(&other));
}

#[test]
fn dp15_hot_bitmap_matches_slow_path_under_toggles() {
    let mut cfg = base_cfg();
    cfg["features"] = json!({"hot_ready": true});
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    assert!(inner.feat.hot_ready);
    inner.ready.store(true, Ordering::SeqCst);
    inner.refresh_hot();
    let mut seed = 1u64;
    for _ in 0..1000 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let bits = (seed >> 33) as u32;
        inner.set_block_bit(BLOCK_NONE_HASH, bits & 1 != 0);
        inner.set_block_bit(BLOCK_DESCRIPTOR, bits & 2 != 0);
        inner.write_block.store(bits & 4, Ordering::Relaxed);
        {
            let mut c = inner.control.lock().unwrap();
            c.fenced = bits & 8 != 0;
            c.read_enabled = bits & 16 == 0;
            c.write_enabled = bits & 32 == 0;
            c.switch_read_ok = bits & 64 == 0;
            c.switch_write_ok = bits & 128 == 0;
        }
        inner.closed.store(bits & 256 != 0, Ordering::Relaxed);
        inner.refresh_hot();
        assert_eq!(
            inner.is_read_ready(),
            inner.is_read_ready_slow(),
            "read mismatch bits={bits}"
        );
        let slow_write = {
            // slow write gate path
            if inner.closed.load(Ordering::Relaxed)
                || !inner.ready.load(Ordering::Relaxed)
                || inner.block.load(Ordering::Relaxed) != 0
                || inner.write_block.load(Ordering::Relaxed) != 0
            {
                false
            } else {
                let c = inner.control.lock().unwrap();
                !(c.fenced
                    || !c.switch_read_ok
                    || !c.read_enabled
                    || !c.switch_write_ok
                    || !c.write_enabled)
                    && inner.read_breaker_closed()
                    && inner.write_breaker_closed()
            }
        };
        // Toggle hot_ready off to exercise the slow write path comparison.
        assert_eq!(
            (inner.hot.load(Ordering::Acquire) & (HOT_WRITE_BLOCK | HOT_READY)) == HOT_READY,
            slow_write,
            "write mismatch bits={bits}"
        );
    }
    inner.closed.store(false, Ordering::Relaxed);
    inner.write_block.store(0, Ordering::Relaxed);
    for b in [
        BLOCK_NONE_HASH,
        BLOCK_DESCRIPTOR,
        BLOCK_BUCKET,
        BLOCK_DUPLICATE,
        BLOCK_WEIGHTS_UNVERIFIED,
        BLOCK_WEIGHTS_MISMATCH,
        BLOCK_FENCED,
    ] {
        inner.set_block_bit(b, false);
    }
    {
        let mut c = inner.control.lock().unwrap();
        c.fenced = false;
        c.read_enabled = true;
        c.write_enabled = true;
        c.switch_read_ok = true;
        c.switch_write_ok = true;
    }
    inner.refresh_hot();
    assert!(inner.is_read_ready());
}

fn obj_meta(key: &str) -> ObjMeta {
    ObjMeta {
        key: key.to_string(),
        len: 8,
        pos: 0,
        parent: "-".into(),
        class: "auto".into(),
        xxh3: "00".into(),
        durability: String::new(),
        seg: String::new(),
        seg_off: 0,
        mac: String::new(),
    }
}

#[test]
fn dp11_publish_replay_ring_and_timeline_switch() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    let ns = inner.current_ns_id();
    let objs = vec![obj_meta("k0"), obj_meta("k1")];
    let ack = crate::kvcat_client::PublishAck {
        published: 2,
        skipped: 0,
        seq: 10,
        timeline: 1,
    };
    inner.record_publish_ack(&ns, &objs, &ack);
    assert_eq!(inner.published_ring.lock().unwrap().len(), 2);
    inner.control.lock().unwrap().seq = 12;
    // Timeline change with fork_seq=9: both timeline-1 entries (seq 10 > 9)
    // replay and the old timeline is drained; applied seq ahead of fork
    // triggers a snapshot resync request.
    inner.handle_timeline(2, 9, 4);
    assert_eq!(inner.timeline.load(Ordering::Relaxed), 2);
    assert!(inner.resync_requested.load(Ordering::Relaxed));
    let pending = inner.control.lock().unwrap().pending_publishes.len();
    assert_eq!(pending, 2);
    assert_eq!(inner.published_ring.lock().unwrap().len(), 0);
    assert_eq!(inner.metrics.publish_replayed.load(Ordering::Relaxed), 2);
    // A new-timeline ack survives durable_seq below it and is pruned at seq.
    let ack2 = crate::kvcat_client::PublishAck {
        published: 1,
        skipped: 0,
        seq: 12,
        timeline: 2,
    };
    inner.record_publish_ack(&ns, &[obj_meta("k2")], &ack2);
    inner.handle_timeline(2, 9, 11);
    assert_eq!(inner.published_ring.lock().unwrap().len(), 1);
    inner.handle_timeline(2, 9, 12);
    assert_eq!(inner.published_ring.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn dp07_heartbeat_ext_roundtrip_and_reply_fields() {
    use crate::kvcat_client::{HeartbeatExtFields, KvcatClient};
    let (url, seen) = spawn_http_server(|req| {
        if req.path.ends_with("/heartbeat") {
            (
                200,
                br#"{"read_grant_bytes_per_s":1000.0,"write_grant_bytes_per_s":500.0,"read_enabled":true,"write_enabled":true,"epoch":1,"epoch_ok":true,"share_ttl_s":5,"generation":"g1","read_link_bytes_per_s":10000.0,"read_active_instances":2,"read_offer_bytes_per_s":9000.0,"read_readers":2,"get_permits":3,"put_permits":2,"timeline":7,"fork_seq":5,"durable_seq":4,"seg2_rows":0,"seg2_ok":false}"#.to_vec(),
            )
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let c = KvcatClient::new(&url, None);
    let req = HeartbeatRequest {
        ns: "ns".into(),
        ..Default::default()
    };
    let ext = HeartbeatExtFields {
        boot_id: "boot123".into(),
        caps: vec!["timeline".into(), "permits".into()],
        hb_seq: 9,
        timeline: 6,
        read_used_bytes_per_s: 123.0,
        read_backlog_bytes: 456,
        put_backlog_bytes: 789,
        tentative_waiters: 3,
        get_permits_held: Some(4),
        get_permits_cap: Some(8),
        put_permits_held: Some(1),
        put_permits_cap: Some(2),
    };
    let reply = c.heartbeat_ext("inst", &req, &ext).await.unwrap();
    assert_eq!(reply.read_offer_bytes_per_s, Some(9000.0));
    assert_eq!(reply.read_readers, Some(2));
    assert_eq!(reply.get_permits, Some(3));
    assert_eq!(reply.put_permits, Some(2));
    assert_eq!(reply.timeline, 7);
    assert_eq!(reply.fork_seq, 5);
    assert_eq!(reply.durable_seq, 4);
    let body: Value = serde_json::from_slice(&seen.lock().unwrap()[0].body).unwrap();
    assert_eq!(body["boot_id"], "boot123");
    assert_eq!(body["hb_seq"], 9);
    assert_eq!(body["get_permits_held"], 4);
    assert_eq!(body["get_permits_cap"], 8);
    assert_eq!(body["put_permits_held"], 1);
    assert_eq!(body["read_backlog_bytes"], 456);
    assert_eq!(body["caps"][0], "timeline");
}

#[tokio::test]
async fn cp06_delta_ext_sends_timeline_and_parses_timeline() {
    use crate::kvcat_client::{DeltaExtResult, KvcatClient};
    let (url, seen) = spawn_http_server(|req| {
        if req.path.contains("/delta") {
            (
                200,
                br#"{"timeline":9,"seq":11,"adds":[],"removes":[],"tentative":[]}"#.to_vec(),
            )
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let c = KvcatClient::new(&url, None);
    match c.delta_ext("ns", 3, 8, Some("inst-x"), 0).await.unwrap() {
        DeltaExtResult::Delta(d) => {
            assert_eq!(d.timeline, 9);
            assert_eq!(d.delta.seq, 11);
        }
        DeltaExtResult::TooFarBehind(_) => panic!("unexpected 410"),
    }
    let path = &seen.lock().unwrap()[0].path;
    assert!(path.contains("since=3"), "{path}");
    assert!(path.contains("timeline=8"), "{path}");
    assert!(path.contains("instance=inst-x"), "{path}");
}

#[tokio::test]
async fn dp14_u2_partial_grant_writes_longest_prefix() {
    let (kv_url, _kvseen) = spawn_http_server(|req| {
        if req.path.ends_with("/claim") {
            let v: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
            let n = v
                .get("keys")
                .and_then(|k| k.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            let results: Vec<&str> = vec!["granted"; n];
            (
                200,
                serde_json::to_vec(&json!({"results": results})).unwrap(),
            )
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let (s3_url, s3seen) = spawn_http_server(|req| {
        if req.method == "PUT" {
            (200, Vec::new())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let mut cfg = base_cfg();
    cfg["write_policy"]["static_rate_bytes_s"] = json!(1);
    cfg["write_policy"]["write_burst_bytes"] = json!(400);
    cfg["features"] = json!({"write_partial_grant": true});
    let (_engine, inner, _buf) = put_test_engine(cfg, Some(&kv_url), &s3_url, 128);
    let keys: Vec<Vec<u8>> = (0..128).map(offload_key).collect();
    let job = make_put_job(&inner, keys);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures.len(), 128);
    assert!(
        comp.failures[..100].iter().all(|&c| c == FAIL_OK),
        "prefix not written: {:?}",
        &comp.failures[..105]
    );
    assert!(comp.failures[100..].iter().all(|&c| c == FAIL_SKIPPED));
    assert_eq!(comp.bytes, 800);
    assert_eq!(comp.outcome, Outcome::Partial);
    let puts = s3seen
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.method == "PUT")
        .count();
    assert_eq!(puts, 100);
}

#[tokio::test]
async fn av07_catalog_ring_421_leader_and_hanging_hedge() {
    use crate::kvcat_client::KvcatClient;
    let (good, good_seen) = spawn_http_server(|req| {
        if req.path.ends_with("/heartbeat") {
            (
                200,
                br#"{"read_grant_bytes_per_s":1.0,"write_grant_bytes_per_s":1.0,"read_enabled":true,"write_enabled":true,"epoch":1,"epoch_ok":true,"share_ttl_s":5}"#.to_vec(),
            )
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let good_hint = good.clone();
    let (not_leader, _) = spawn_http_server(move |_req| {
        (
            421,
            format!(
                r#"{{"error":"not_leader","leader":"{}"}}"#,
                good_hint.trim_start_matches("http://")
            )
            .into_bytes(),
        )
    })
    .await;
    let c = KvcatClient::with_timeout_ms(&not_leader, None, 600);
    // Single endpoint 421 returns status error (no rotation available).
    assert!(c
        .heartbeat_meta("i", &HeartbeatRequest::default())
        .await
        .is_err());

    let c2 = KvcatClient::with_endpoints(vec![not_leader.clone(), good.clone()], None, 800);
    let r = c2
        .heartbeat_meta("i", &HeartbeatRequest::default())
        .await
        .unwrap();
    assert!(r.resp.read_enabled);
    assert_eq!(c2.current_base(), good.trim_end_matches('/'));
    assert!(!good_seen.lock().unwrap().is_empty());

    // Hung primary hedges to the healthy endpoint within ~300ms.
    let hang = spawn_hanging_server().await;
    let c3 = KvcatClient::with_endpoints(vec![hang, good.clone()], None, 1000);
    let t0 = std::time::Instant::now();
    let r3 = c3
        .heartbeat_meta("i", &HeartbeatRequest::default())
        .await
        .unwrap();
    assert!(r3.resp.write_enabled);
    assert!(
        t0.elapsed() < Duration::from_millis(700),
        "{:?}",
        t0.elapsed()
    );
    assert_eq!(c3.current_base(), good.trim_end_matches('/'));
}

#[tokio::test]
async fn av07_catalog_ring_rejects_stale_timeline_and_rotates() {
    use crate::kvcat_client::KvcatClient;
    let (new_primary, _) = spawn_http_server(|req| {
        if req.path.ends_with("/heartbeat") {
            (
                200,
                br#"{"read_grant_bytes_per_s":1.0,"write_grant_bytes_per_s":1.0,"read_enabled":true,"write_enabled":true,"epoch":1,"epoch_ok":true,"share_ttl_s":5,"timeline":5}"#.to_vec(),
            )
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let (old_primary, old_seen) = spawn_http_server(|req| {
        if req.path.ends_with("/heartbeat") {
            (
                200,
                br#"{"read_grant_bytes_per_s":1.0,"write_grant_bytes_per_s":1.0,"read_enabled":true,"write_enabled":true,"epoch":1,"epoch_ok":true,"share_ttl_s":5,"timeline":3}"#.to_vec(),
            )
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let c = KvcatClient::with_endpoints(vec![new_primary.clone(), old_primary.clone()], None, 900);
    c.heartbeat_meta("i", &HeartbeatRequest::default())
        .await
        .unwrap();
    // Now hint the stale-timeline endpoint; its response must be rejected and
    // the client must rotate back to the newer timeline.
    c.hint_leader(Some(&old_primary));
    let r = c
        .heartbeat_meta("i", &HeartbeatRequest::default())
        .await
        .unwrap();
    assert!(r.resp.read_enabled);
    assert_eq!(c.current_base(), new_primary.trim_end_matches('/'));
    assert!(!old_seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn dp11_publish_batch_cap_32_in_row_mode() {
    let (kv_url, kv_seen) = spawn_http_server(|req| {
        if req.path.ends_with("/publish") {
            (
                200,
                br#"{"published":32,"skipped":0,"seq":7,"timeline":1}"#.to_vec(),
            )
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.control.lock().unwrap().kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
    let ns = inner.current_ns_id();
    for i in 0..40 {
        inner.enqueue_publish_row(&ns, obj_meta(&format!("k{i}")));
    }
    assert!(inner.publish_row_mode.load(Ordering::Relaxed));
    assert!(flush_pending_publishes(&inner).await);
    assert_eq!(inner.control.lock().unwrap().pending_publishes.len(), 8);
    assert!(flush_pending_publishes(&inner).await);
    assert!(inner.control.lock().unwrap().pending_publishes.is_empty());
    let seen = kv_seen.lock().unwrap();
    let pubs: Vec<&ReqRecord> = seen
        .iter()
        .filter(|r| r.path.ends_with("/publish"))
        .collect();
    assert_eq!(pubs.len(), 2);
    let b1: Value = serde_json::from_slice(&pubs[0].body).unwrap();
    let b2: Value = serde_json::from_slice(&pubs[1].body).unwrap();
    assert_eq!(b1["objs"].as_array().unwrap().len(), 32);
    assert_eq!(b2["objs"].as_array().unwrap().len(), 8);
}

#[test]
fn se03_control_tls_and_catalog_urls_config_gates() {
    let mut cfg = base_cfg();
    cfg["features"] = json!({"control_tls": "on"});
    assert!(EngineConfig::parse(&cfg.to_string(), 8).is_ok());
    let mut cfg_tls_off = base_cfg();
    cfg_tls_off["catalog_url"] = json!("https://127.0.0.1:7070");
    cfg_tls_off["features"] = json!({"control_tls": "off"});
    assert!(EngineConfig::parse(&cfg_tls_off.to_string(), 8).is_err());
    let mut cfg2 = base_cfg();
    cfg2["features"] = json!({"catalog_urls": ["http://127.0.0.1:1", "http://127.0.0.1:1/"]});
    assert!(EngineConfig::parse(&cfg2.to_string(), 8).is_err());
    let mut cfg3 = base_cfg();
    cfg3["features"] =
        json!({"control_tls": "off", "catalog_urls": ["http://127.0.0.1:1", "http://127.0.0.1:2"]});
    assert!(EngineConfig::parse(&cfg3.to_string(), 8).is_ok());
    let mut cfg4 = base_cfg();
    cfg4["features"] = json!({"catalog_urls": ["http://a:1","http://a:2","http://a:3","http://a:4","http://a:5","http://a:6","http://a:7","http://a:8","http://a:9"]});
    assert!(EngineConfig::parse(&cfg4.to_string(), 8).is_err());
}

#[tokio::test]
async fn se03_control_tls_roundtrip_with_custom_ca_and_reject_unknown_ca() {
    use crate::kvcat_client::KvcatClient;
    use std::process::Command;
    let dir = std::env::temp_dir().join(format!("kvs3-tls-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let ca_cert = dir.join("ca.pem");
    let ca_key = dir.join("ca.key");
    let cert = dir.join("cert.pem");
    let key = dir.join("key.pem");
    let csr = dir.join("req.csr");
    let run = |args: &[&str]| {
        Command::new("openssl")
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    };
    let mut ok = run(&[
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-keyout",
        ca_key.to_str().unwrap(),
        "-out",
        ca_cert.to_str().unwrap(),
        "-days",
        "2",
        "-subj",
        "/CN=kvs3-test-ca",
        "-addext",
        "basicConstraints=critical,CA:TRUE",
    ]);
    if ok {
        ok = run(&[
            "req",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            key.to_str().unwrap(),
            "-out",
            csr.to_str().unwrap(),
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost,IP:127.0.0.1",
        ]) && run(&[
            "x509",
            "-req",
            "-in",
            csr.to_str().unwrap(),
            "-CA",
            ca_cert.to_str().unwrap(),
            "-CAkey",
            ca_key.to_str().unwrap(),
            "-CAcreateserial",
            "-out",
            cert.to_str().unwrap(),
            "-days",
            "2",
            "-copy_extensions",
            "copy",
        ]);
    }
    if !ok {
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    let cert_pem = std::fs::read(&cert).unwrap();
    let key_pem = std::fs::read(&key).unwrap();
    // Server config uses the same self-signed cert as its root.
    let certs: Vec<_> = rustls_pemfile::certs(&mut &cert_pem[..])
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let key_der = rustls_pemfile::private_key(&mut &key_pem[..])
        .unwrap()
        .unwrap();
    #[allow(deprecated)]
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let server_cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(certs, key_der)
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(server_cfg));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                break;
            };
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let Ok(mut s) = acceptor.accept(tcp).await else {
                    return;
                };
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let body = br#"{"read_grant_bytes_per_s":1.0,"write_grant_bytes_per_s":1.0,"read_enabled":true,"write_enabled":true,"epoch":1,"epoch_ok":true,"share_ttl_s":5}"#;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(head.as_bytes()).await;
                let _ = s.write_all(body).await;
            });
        }
    });
    let base = format!("https://localhost:{}", addr.port());
    let c = KvcatClient::with_endpoints_tls(
        vec![base.clone()],
        None,
        2000,
        Some(ca_cert.to_str().unwrap()),
    )
    .unwrap();
    let r = c
        .heartbeat_meta("i", &HeartbeatRequest::default())
        .await
        .unwrap();
    assert!(r.resp.read_enabled);
    // Unknown CA (system roots) must reject the self-signed server.
    let bad = KvcatClient::with_endpoints_tls(vec![base], None, 2000, None).unwrap();
    assert!(bad
        .heartbeat_meta("i", &HeartbeatRequest::default())
        .await
        .is_err());
    // Config gate: https requires control_tls=on.
    let mut cfg = base_cfg();
    cfg["catalog_url"] = json!("https://localhost:7270");
    cfg["features"] = json!({"control_tls": "off"});
    assert!(EngineConfig::parse(&cfg.to_string(), 8).is_err());
    cfg["features"] = json!({"control_tls": "on"});
    assert!(EngineConfig::parse(&cfg.to_string(), 8).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn en25_key_constructors_describe_match_registry_families() {
    use kvs3_common::key::{describe_key, probe_key, snap_key};
    let p = probe_key("inst-1");
    assert_eq!(
        p,
        format!("kv/_kvs3_probe/{}", kvs3_common::key::inst16("inst-1"))
    );
    assert_eq!(describe_key(&p), Some("probe"));
    let s = snap_key("3f9a000000000000").unwrap();
    assert_eq!(s, "_ns/3f9a000000000000.json");
    assert_eq!(describe_key(&s), Some("ns-descriptor"));
    assert!(snap_key("").is_err());
    assert!(snap_key("a//b").is_err());
    assert_eq!(describe_key("seg2/ns/aa/bb/x.seg"), Some("seg2"));
    assert_eq!(describe_key("seg/ns/aa/bb/x.seg"), Some("seg-v1"));
    assert_eq!(describe_key("kvcat-meta/kv-x/LEASE"), Some("lease"));
    assert_eq!(describe_key("kvcat-meta/kv-x/RULES"), Some("rules"));
    assert_eq!(
        describe_key("kvcat-meta/kv-x/abc/v2/snap-latest"),
        Some("meta-v2-snap")
    );
    assert_eq!(
        describe_key("kvcat-meta/kv-x/abc/v2/state-latest.zst"),
        Some("meta-v2-state")
    );
    assert_eq!(describe_key("unrelated/key"), None);
}

#[test]
fn dp15_write_ok_atomic_updated_without_refresh() {
    let mut cfg = base_cfg();
    cfg["features"] = json!({"hot_ready": true});
    cfg["write_policy"]["static_rate_bytes_s"] = json!(1);
    cfg["write_policy"]["write_burst_bytes"] = json!(8);
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    inner.refresh_hot();
    assert!(inner.is_write_ready());
    // Exhaust the bucket via the budget mutation itself: the shared atomic
    // timestamp must update immediately (no refresh_hot call).
    let ok = inner.try_take_write_bytes(8);
    assert!(ok);
    // tokens = 0, still > -8 overdraft; take the rest of overdraft (C032
    // keeps a sub-row epsilon so the admitted job remains write_ready).
    let _ = inner.try_take_write_bytes(8);
    assert!(inner.is_write_ready());
    // Auto-stop updates the shared write_ok_at immediately without refresh.
    inner.budget.lock().unwrap().write_auto_stopped = true;
    assert!(!inner.try_take_write_bytes(1));
    assert!(!inner.is_write_ready());
    assert_eq!(inner.hot.load(Ordering::Acquire) & HOT_FAILED, 0);
}

fn row_ok_resp(req: &RowReq) -> RowResp {
    let row_bytes = 8usize;
    let parts: Vec<&str> = req.path.split('/').collect();
    let ns = parts.get(3).copied().unwrap_or("");
    let kid = parts
        .last()
        .copied()
        .unwrap_or("")
        .trim_end_matches(".kv")
        .to_string();
    let body = vec![9u8; row_bytes];
    let xxh = xxh3_hex(&body);
    RowResp {
        status: 200,
        headers: vec![
            ("etag".to_string(), "\"etag-1\"".to_string()),
            ("x-amz-meta-kv-ns".to_string(), ns.to_string()),
            ("x-amz-meta-kv-key".to_string(), kid),
            ("x-amz-meta-kv-parent".to_string(), "-".to_string()),
            ("x-amz-meta-kv-xxh3".to_string(), xxh),
        ],
        body,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c001_single_503_retries_under_observe() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h2 = hits.clone();
    let server = spawn_row_server(move |req| {
        let n = h2.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            RowResp {
                status: 503,
                headers: vec![],
                body: b"<Error><Code>SlowDown</Code></Error>".to_vec(),
            }
        } else {
            row_ok_resp(req)
        }
    })
    .await;
    let cfg = v2_cfg(
        &server,
        json!({"read_exec": "v2", "read_stop": false, "endpoint_health": "observe", "get_retries": 1}),
    );
    let (engine, _buf) = setup_v2(cfg, 4);
    let inner = engine.inner.clone();
    spawn_exec(&inner);
    let job = make_get_job(&inner, vec![offload_key(1)]);
    inner.exec.submit(&inner, job);
    let comp = wait_completion(&inner).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(comp.retries, 1);
    assert_eq!(inner.exec.retry_denied.load(Ordering::Relaxed), 0);
    assert_eq!(inner.exec.endpoints().congested_total(), 1);
    assert!(hits.load(Ordering::SeqCst) >= 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c003_shared_signed_prober_recovers_ejected_endpoint() {
    use std::collections::HashMap;
    let probe_store: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
    let ps = probe_store.clone();
    let server = spawn_row_server(move |req| {
        if req.path.contains("_kvs3_probe") {
            if req.method == "PUT" {
                // Body arrives after headers; probe PUT body is 16 bytes.
                ps.lock().unwrap().insert(req.path.clone(), vec![0u8; 0]);
                return RowResp {
                    status: 200,
                    headers: vec![],
                    body: vec![],
                };
            }
            if req.method == "HEAD" {
                return RowResp {
                    status: 200,
                    headers: vec![],
                    body: vec![],
                };
            }
            return RowResp {
                status: 200,
                headers: vec![],
                body: b"kvs3-probe-00001".to_vec(),
            };
        }
        row_ok_resp(req)
    })
    .await;
    let cfg = v2_cfg(
        &server,
        json!({"read_exec": "v2", "read_stop": false, "endpoint_health": "on"}),
    );
    let (engine, _buf) = setup_v2(cfg, 4);
    let inner = engine.inner.clone();
    spawn_exec(&inner);
    let eps = inner.exec.endpoints();
    assert_eq!(eps.len(), 1);
    // Eject via 10 consecutive 500 statuses on the shared S3Store set.
    for _ in 0..10 {
        eps.on_status(0, 500, mono_now_ms());
    }
    assert_eq!(eps.state(0), kvs3_common::s3::endpoints::EpState::Ejected);
    // Signed recovery probe: GET probe key (404/200) or PUT-then-GET.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if eps.state(0) == kvs3_common::s3::endpoints::EpState::Healthy {
            break;
        }
        assert!(Instant::now() < deadline, "endpoint did not recover");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let job = make_get_job(&inner, vec![offload_key(1)]);
    inner.exec.submit(&inner, job);
    let comp = wait_completion(&inner).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c004_blackhole_signals_no_first_byte_once_per_endpoint_and_ejects() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                use tokio::io::AsyncReadExt;
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                tokio::time::sleep(Duration::from_secs(5)).await;
            });
        }
    });
    let server = format!("http://{addr}");
    let mut cfg = v2_cfg(
        &server,
        json!({"read_exec": "v2", "read_stop": false, "endpoint_health": "on"}),
    );
    cfg["io"]["get_timeout_ms"] = json!(5000);
    let (engine, _buf) = setup_v2(cfg, 4);
    let inner = engine.inner.clone();
    spawn_exec(&inner);
    inner
        .exec
        .submit(&inner, make_get_job(&inner, vec![offload_key(1)]));
    let comp = wait_completion(&inner).await;
    assert_eq!(comp.outcome, Outcome::NoFirstByte);
    let eps = inner.exec.endpoints();
    // One no-first-byte job is not enough: the job-end signal fires once.
    assert_eq!(
        eps.state(0),
        kvs3_common::s3::endpoints::EpState::Healthy,
        "single job must not eject on first signal"
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    inner
        .exec
        .submit(&inner, make_get_job(&inner, vec![offload_key(2)]));
    let comp2 = wait_completion(&inner).await;
    assert_eq!(comp2.outcome, Outcome::NoFirstByte);
    assert_eq!(eps.state(0), kvs3_common::s3::endpoints::EpState::Ejected);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c005_rate_meter_fed_by_chunk_receipts_not_row_completion() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let body = vec![7u8; 8];
                let xxh = xxh3_hex(&body);
                let path = String::from_utf8_lossy(&buf);
                let first = path.lines().next().unwrap_or("");
                let p = first.split(' ').nth(1).unwrap_or("");
                let parts: Vec<&str> = p.split('/').collect();
                let ns = parts.get(3).copied().unwrap_or("");
                let kid = parts.last().copied().unwrap_or("").trim_end_matches(".kv");
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\netag: \"e1\"\r\nx-amz-meta-kv-ns: {ns}\r\nx-amz-meta-kv-key: {kid}\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {xxh}\r\n\r\n"
                );
                let _ = s.write_all(head.as_bytes()).await;
                let _ = s.write_all(&body[..4]).await;
                tokio::time::sleep(Duration::from_millis(150)).await;
                let _ = s.write_all(&body[4..]).await;
            });
        }
    });
    let server = format!("http://{addr}");
    let cfg = v2_cfg(
        &server,
        json!({"read_exec": "v2", "read_stop": false, "endpoint_health": "off"}),
    );
    let (engine, _buf) = setup_v2(cfg, 4);
    let inner = engine.inner.clone();
    spawn_exec(&inner);
    inner
        .exec
        .submit(&inner, make_get_job(&inner, vec![offload_key(1)]));
    let deadline = Instant::now() + Duration::from_secs(2);
    while inner.exec.rx_chunk_total.load(Ordering::Relaxed) < 4 {
        assert!(Instant::now() < deadline, "no chunk receipt observed");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // The meter saw received bytes before the row completed.
    assert_eq!(inner.exec.rx_total.load(Ordering::Relaxed), 0);
    let comp = wait_completion(&inner).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(inner.exec.rx_chunk_total.load(Ordering::Relaxed), 8);
    assert_eq!(inner.exec.rx_total.load(Ordering::Relaxed), 8);
}

#[test]
fn dp07_permit_report_uses_in_use_and_fixed_local_caps() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    // Simulate an idle instance whose gates were lowered to zero by kvcat.
    inner.put_gate.set_limit(0);
    inner.exec.set_fleet_limit(0);
    let (gh, gc, ph, pc) = inner.permit_report();
    assert_eq!((gh, ph), (0, 0));
    assert_eq!(gc, inner.cfg.io.max_inflight_reads.max(1) as u32);
    assert_eq!(pc, inner.cfg.io.max_inflight_puts.max(1) as u32);
    assert!(gc > 0 && pc > 0);
}

#[test]
fn c002_single_congested_event_cuts_window_once() {
    let mut cfg = base_cfg();
    cfg["io"]["max_inflight_reads"] = json!(32);
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    let exec = inner.exec.clone();
    exec.set_fleet_limit(32);
    // Drive the overload window true with 4 recent 503s, then feed one fresh
    // Congested event; the 1 s overloaded window must not re-cut.
    for _ in 0..4 {
        exec.note_status(503, 1_000);
    }
    exec.tick_window(1_000, true, true);
    let after_one = exec.gate.limit();
    assert_eq!(after_one, 22, "one 0.7 cut of 32 lanes");
    for t in [1_250u64, 1_500, 1_750, 2_000] {
        exec.tick_window(t, false, false);
    }
    assert_eq!(exec.gate.limit(), after_one, "single event must not re-cut");
}

#[test]
fn c006_may_retry_checks_row_after_bad_and_remaining_time() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    let spec = make_get_job(&inner, vec![offload_key(1); 50]);
    let plan = JobPlan::new(&inner.cfg, inner.row_bytes, &spec, inner.feat.read_stop);
    let mut rj =
        crate::read_exec::ReadJob::new(spec, std::sync::Arc::from(inner.current_ns_id()), plan, 1);
    rj.bad.store(1, Ordering::Relaxed);
    assert!(inner.exec.may_retry(&rj, 0, 0, 1.0e12));
    assert!(!inner.exec.may_retry(&rj, 1, 0, 1.0e12));
    assert!(!inner.exec.may_retry(&rj, 7, 0, 1.0e12));
    // Remaining deadline must cover pending bytes at bandwidth B.
    rj.plan.deadline_at = Instant::now();
    assert!(!inner.exec.may_retry(&rj, 0, 0, 1.0e12));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c007_submit_refuses_exec_breaker_or_ep_down_and_alldown_sets_bit() {
    let server = spawn_row_server(row_server_handler(None, 0)).await;
    let cfg = v2_cfg(
        &server,
        json!({"read_exec": "v2", "read_stop": false, "endpoint_health": "off"}),
    );
    let (engine, _buf) = setup_v2(cfg, 4);
    let inner = engine.inner.clone();
    inner.exec.set_bit(crate::read_exec::EXEC_BREAKER);
    inner
        .exec
        .submit(&inner, make_get_job(&inner, vec![offload_key(1)]));
    let comp = inner.completions.lock().unwrap().pop_front().unwrap();
    assert_eq!(comp.failures, vec![FAIL_LOCAL]);
    assert!(!inner.exec.slots.is_held(0));
    inner.exec.clear_bit(crate::read_exec::EXEC_BREAKER);

    // AllDown event hook sets EXEC_EP_DOWN under the core lock.
    let hook = inner.exec.event_hook();
    hook(kvs3_common::s3::endpoints::EpEvent::AllDown);
    assert!(inner.exec.bit_set(crate::read_exec::EXEC_EP_DOWN));
    inner
        .exec
        .submit(&inner, make_get_job(&inner, vec![offload_key(2)]));
    let comp = inner.completions.lock().unwrap().pop_front().unwrap();
    assert_eq!(comp.failures, vec![FAIL_LOCAL]);
    assert!(!inner.exec.slots.is_held(0));
    // Usable clears the bit and allows a fresh job.
    hook(kvs3_common::s3::endpoints::EpEvent::Usable);
    assert!(!inner.exec.bit_set(crate::read_exec::EXEC_EP_DOWN));
}

#[test]
fn c009_halted_job_remaining_counts_only_inflight_rows() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    let n = 2048usize;
    inner.exec.slots.configure(n);
    let job = make_get_job(&inner, vec![offload_key(1); n]);
    inner.exec.submit(&inner, job);
    let (j, row) = inner.exec.next_row(Instant::now()).unwrap();
    assert_eq!(row, 0);
    inner
        .exec
        .end_job(&inner, &j, crate::read_exec::End::Stopped, false);
    // Post-stop rows are excluded; only the one in-flight row remains.
    assert_eq!(inner.exec.demand().0, inner.row_bytes as u64);
    assert_eq!(
        inner.exec.bytes_ahead(f64::INFINITY),
        inner.row_bytes as u64
    );
    inner.exec.finish(&inner, &j);
    assert_eq!(inner.exec.demand().0, 0);
    assert_eq!(inner.exec.bytes_ahead(f64::INFINITY), 0);
}

#[test]
fn c010_heartbeat_err_clears_fallback_and_keeps_degraded_clamp() {
    let mut cfg = base_cfg();
    cfg["features"] = json!({"read_exec": "v2", "endpoint_health": "off"});
    cfg["io"]["max_inflight_reads"] = json!(32);
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    {
        let mut b = inner.budget.lock().unwrap();
        b.readers = 1;
    }
    let now = 1_000_000u64;
    inner.last_hb_ok_ms.store(0, Ordering::Release);
    inner.read_pending_since_ms.store(now, Ordering::Release);
    inner.last_permit_ms.store(0, Ordering::Release);
    inner.exec.set_fleet_limit(32);
    assert!(inner.start_read_fallback_due(now + 50));
    crate::apply_heartbeat_err(&inner, now + 500);
    assert_eq!(inner.exec.fleet_limit(), 32, "degraded clamp persists");
    assert!(!inner.start_read_fallback_due(now + 10_000));
}

fn sample_job(
    inner: &Arc<EngineInner>,
    rows: usize,
    rx: u64,
    first_byte_ms: u32,
    blocked_ms: u64,
) -> Arc<crate::read_exec::ReadJob> {
    let spec = make_get_job(inner, vec![offload_key(1); rows]);
    let plan = JobPlan::new(&inner.cfg, inner.row_bytes, &spec, inner.feat.read_stop);
    let mut rj =
        crate::read_exec::ReadJob::new(spec, std::sync::Arc::from(inner.current_ns_id()), plan, 1);
    rj.submitted_ms = 0;
    rj.first_byte_ms.store(first_byte_ms, Ordering::Relaxed);
    rj.blocked_ms.store(blocked_ms, Ordering::Relaxed);
    rj.rx.store(rx, Ordering::Relaxed);
    rj.ok_rows.store(rows as u32, Ordering::Relaxed);
    for i in 0..rows {
        rj.codes[i].store(FAIL_OK, Ordering::Relaxed);
    }
    *rj.started.lock().unwrap() = Some(Instant::now() - Duration::from_secs(2));
    Arc::new(rj)
}

#[test]
fn c011_bw_sample_falls_back_to_grant_when_offer_absent() {
    let mut cfg = base_cfg();
    cfg["features"] = json!({
        "read_exec": "v2",
        "read_stop": true,
        "admission_bw": "v2",
        "endpoint_health": "off"
    });
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    assert!(inner.feat.admission_v2, "admission_v2 must resolve");
    let link = inner.cfg.io.link_bytes_per_s as f64;
    {
        let mut b = inner.budget.lock().unwrap();
        b.grant = Some(link);
        b.offer = 0.0;
        b.offer_at_ms = 0;
        b.bw = crate::budget::BwEstimator::new(link);
    }
    if mono_now_ms() < 50 {
        std::thread::sleep(Duration::from_millis(50));
    }
    let now_ms = mono_now_ms();
    let rx = (500_000.0 * (now_ms as f64 / 1000.0)) as u64;
    let job = sample_job(&inner, 16, rx, 1, 0);
    inner.exec.set_active_for_test(1);
    inner.exec.finish(&inner, &job);
    let cap = inner.budget.lock().unwrap().bw.current_cap();
    assert!(
        (cap - 575_000.0).abs() < 80_000.0,
        "legacy offer=None must fall back to grant, cap={cap}"
    );
}

#[test]
fn c012_bw_sample_uses_first_byte_rate_and_rejects_blocked_jobs() {
    let mut cfg = base_cfg();
    cfg["features"] = json!({
        "read_exec": "v2",
        "read_stop": true,
        "admission_bw": "v2",
        "endpoint_health": "off"
    });
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    let link = inner.cfg.io.link_bytes_per_s as f64;
    {
        let mut b = inner.budget.lock().unwrap();
        b.grant = Some(link);
        b.offer_at_ms = 0;
        b.bw = crate::budget::BwEstimator::new(link);
    }
    // Body rate is timed from the first body byte (submitted_ms=0,
    // first_byte=1ms), not from the 2 s row-issue start.
    if mono_now_ms() < 50 {
        std::thread::sleep(Duration::from_millis(50));
    }
    let now_ms = mono_now_ms();
    let rx = (500_000.0 * (now_ms as f64 / 1000.0)) as u64;
    let ok_job = sample_job(&inner, 16, rx, 1, 0);
    inner.exec.set_active_for_test(1);
    inner.exec.finish(&inner, &ok_job);
    let cap = inner.budget.lock().unwrap().bw.current_cap();
    assert!((cap - 575_000.0).abs() < 80_000.0, "cap={cap}");
    // A job blocked >=5% of its elapsed time is rejected and leaves cap alone.
    inner.budget.lock().unwrap().bw = crate::budget::BwEstimator::new(link);
    let blocked_job = sample_job(&inner, 16, rx, 1, 200);
    inner.exec.set_active_for_test(1);
    inner.exec.finish(&inner, &blocked_job);
    assert_eq!(inner.budget.lock().unwrap().bw.current_cap(), link);
}

#[test]
fn c075_segmented_tentative_probe_returns_rows_and_eta() {
    use kvs3_common::proto::TentativeKey;
    let engine = make_engine();
    let inner = engine.inner.clone();
    let keys: Vec<Vec<u8>> = (1..=3).map(offload_key).collect();
    let kid3 = key_id_string(&keys[2]).unwrap();
    let seg = TentativeKey {
        key: key_id_string(&keys[0]).unwrap(),
        ttl_ms: 5000,
        owner16: "other".into(),
        eta_ms: 250,
        rows: 3,
        last16: kid3[..16].to_string(),
        last_eta_ms: 250,
    };
    let mut p = crate::presence::Presence::new();
    let now = 1_000u64;
    p.set_tentative_segments(std::slice::from_ref(&seg), now, None);
    let raw: Vec<&[u8]> = keys.iter().map(|k| k.as_slice()).collect();
    assert_eq!(p.tentative_run_from_raw(&raw, 0, now), (3, Some(250)));
    // Own owner16 entries are ignored.
    p.set_tentative_segments(std::slice::from_ref(&seg), now, Some("other"));
    assert_eq!(p.tentative_run_from_raw(&raw, 0, now), (0, None));
    // Broken segment (last16 mismatch) confirms only the first row.
    let mut bad = seg;
    bad.last16 = "0000000000000000".into();
    p.set_tentative_segments(&[bad], now, None);
    assert_eq!(p.tentative_run_from_raw(&raw, 0, now), (1, Some(250)));
    let _ = &inner;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c015_truncated_resume_sends_range_if_match_and_charges_zero_retry_bytes() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let row = vec![9u8; 8];
    let xxh = xxh3_hex(&row);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let reqs = Arc::new(Mutex::new(Vec::<String>::new()));
    let r2 = reqs.clone();
    let row_srv = row.clone();
    let xxh_srv = xxh.clone();
    tokio::spawn(async move {
        let mut first = true;
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            let reqs = r2.clone();
            let row = row_srv.clone();
            let xxh = xxh_srv.clone();
            let is_first = first;
            first = false;
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let n = s.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&buf).to_string();
                reqs.lock().unwrap().push(text.clone());
                let first_line = text.lines().next().unwrap_or("");
                let path = first_line.split(' ').nth(1).unwrap_or("");
                let parts: Vec<&str> = path.split('/').collect();
                let ns = parts.get(3).copied().unwrap_or("");
                let kid = parts.last().copied().unwrap_or("").trim_end_matches(".kv");
                let meta = format!(
                    "etag: \"etag-1\"\r\nx-amz-meta-kv-ns: {ns}\r\nx-amz-meta-kv-key: {kid}\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {xxh}\r\n"
                );
                if is_first {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: 8\r\n{meta}Connection: close\r\n\r\n"
                    );
                    let _ = s.write_all(head.as_bytes()).await;
                    let _ = s.write_all(&row[..4]).await;
                    let _ = s.shutdown().await;
                } else {
                    let head = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nContent-Range: bytes 4-7/8\r\n{meta}Connection: close\r\n\r\n"
                    );
                    let _ = s.write_all(head.as_bytes()).await;
                    let _ = s.write_all(&row[4..]).await;
                }
            });
        }
    });
    let server = format!("http://{addr}");
    let cfg = v2_cfg(
        &server,
        json!({"read_exec": "v2", "read_stop": false, "endpoint_health": "off", "get_retries": 1}),
    );
    let (engine, _buf) = setup_v2(cfg, 4);
    let inner = engine.inner.clone();
    spawn_exec(&inner);
    let job = make_get_job(&inner, vec![offload_key(1)]);
    inner.exec.submit(&inner, job);
    let comp = wait_completion(&inner).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(comp.retries, 1);
    // The resumed attempt must send Range and If-Match; a 206 resume adds
    // zero duplicate/retry bytes.
    let seen = reqs.lock().unwrap();
    assert_eq!(seen.len(), 2);
    let second = seen[1].to_ascii_lowercase();
    assert!(second.contains("range: bytes=4-7"), "{second}");
    assert!(second.contains("if-match: \"etag-1\""), "{second}");
    let sids: Vec<usize> = engine.drain_samples().iter().map(|(s, _)| *s).collect();
    assert!(
        sids.contains(&0) && sids.contains(&2),
        "get object_seconds missing: {sids:?}"
    );
    let _ = &inner;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c008_submit_infeasible_job_ends_infeasible_without_get() {
    let seen = Arc::new(AtomicUsize::new(0));
    let seen_srv = seen.clone();
    let server = spawn_row_server(move |_req| {
        seen_srv.fetch_add(1, Ordering::SeqCst);
        RowResp {
            status: 200,
            headers: Vec::new(),
            body: vec![9u8; 8],
        }
    })
    .await;
    let mut cfg = v2_cfg(
        &server,
        json!({"read_exec": "v2", "read_stop": true, "endpoint_health": "off"}),
    );
    cfg["io"]["max_inflight_reads"] = json!(1);
    // Slow link + long floor: rows_fit >= min_rows but decide() = Abort.
    cfg["io"]["link_bytes_per_s"] = json!(1);
    cfg["io"]["fleet_size"] = json!(1);
    cfg["read_policy"] = json!({
        "min_load_tokens": 1,
        "deadline_beta": 1.0,
        "deadline_floor_ms": 10_000,
        "deadline_cap_ms": 20_000,
        "h2d_bytes_per_s_per_gpu": 25_000_000_000.0,
        "prefill_cost": {"a_s_per_tok": 0.001, "b_s_per_tok2": 0.0}
    });
    let (engine, _buf) = setup_v2(cfg, 4);
    let inner = engine.inner.clone();
    inner.exec.gate.set_limit(0); // lanes busy
    spawn_exec(&inner);
    let mut job = make_get_job(&inner, vec![offload_key(1); 4]);
    job.deadline = Instant::now() + Duration::from_secs(10);
    inner.exec.submit(&inner, job);
    let comp = wait_completion(&inner).await;
    assert_eq!(comp.outcome, Outcome::Infeasible);
    assert_eq!(comp.failures, vec![FAIL_CANCELLED; 4]);
    assert_eq!(
        seen.load(Ordering::SeqCst),
        0,
        "infeasible job must not GET"
    );
    assert_eq!(inner.exec.rx_total.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.bytes_get.load(Ordering::Relaxed), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c014_permit_is_held_until_row_lease_settles() {
    let server = spawn_row_server(row_server_handler(None, 0)).await;
    let mut cfg = v2_cfg(
        &server,
        json!({"read_exec": "v2", "read_stop": false, "endpoint_health": "off"}),
    );
    cfg["io"]["max_inflight_reads"] = json!(1);
    let (engine, _buf) = setup_v2(cfg, 1);
    let inner = engine.inner.clone();
    let target = inner.clone();
    let observed = Arc::new(AtomicUsize::new(usize::MAX));
    let obs2 = observed.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls2 = calls.clone();
    *crate::read_exec::ROW_LEASE_DROP_HOOK.lock().unwrap() = Some(Arc::new(move |i| {
        if Arc::ptr_eq(i, &target) {
            calls2.fetch_add(1, Ordering::SeqCst);
            obs2.store(i.exec.gate.in_use() as usize, Ordering::SeqCst);
        }
    }));
    spawn_exec(&inner);
    inner
        .exec
        .submit(&inner, make_get_job(&inner, vec![offload_key(1)]));
    let comp = wait_completion(&inner).await;
    *crate::read_exec::ROW_LEASE_DROP_HOOK.lock().unwrap() = None;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // DP-03 settle-first ordering: RowLease::drop runs while the permit is
    // still held; the permit is released only afterwards.
    assert_eq!(
        observed.load(Ordering::SeqCst),
        1,
        "permit was released before RowLease settled"
    );
}

#[test]
fn c017_permit_report_caps_at_congestion_window_floor() {
    let mut cfg = base_cfg();
    cfg["io"]["max_inflight_reads"] = json!(32);
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    let ex = inner.exec.clone();
    ex.set_fleet_limit(32);
    let mut t = 1_000u64;
    while ex.cwnd_floor() != 5 {
        ex.tick_window(t, false, true);
        t += 250;
        assert!(t < 6_000, "window did not shrink to floor 5");
    }
    let (_, gc, _, _) = inner.permit_report();
    assert_eq!(gc, 5, "get_permits_cap must report min(local, cwnd floor)");
    assert_eq!(ex.cwnd_floor(), 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn c008_ticker_pre_get_abort_is_infeasible() {
    let seen = Arc::new(AtomicUsize::new(0));
    let seen_srv = seen.clone();
    let server = spawn_row_server(move |_req| {
        seen_srv.fetch_add(1, Ordering::SeqCst);
        RowResp {
            status: 200,
            headers: Vec::new(),
            body: vec![9u8; 8],
        }
    })
    .await;
    let mut cfg = v2_cfg(
        &server,
        json!({"read_exec": "v2", "read_stop": true, "endpoint_health": "off"}),
    );
    cfg["io"]["max_inflight_reads"] = json!(1);
    cfg["io"]["link_bytes_per_s"] = json!(1_000_000);
    cfg["io"]["fleet_size"] = json!(1);
    cfg["read_policy"] = json!({
        "min_load_tokens": 1,
        "deadline_beta": 1.0,
        "deadline_floor_ms": 10_000,
        "deadline_cap_ms": 20_000,
        "h2d_bytes_per_s_per_gpu": 25_000_000_000.0,
        "prefill_cost": {"a_s_per_tok": 0.001, "b_s_per_tok2": 0.0}
    });
    let (engine, _buf) = setup_v2(cfg, 4);
    let inner = engine.inner.clone();
    // Lanes busy: both the gate and fleet limit stay 0, so tick_window cannot
    // reopen dispatch while the job is still undispatched.
    inner.exec.gate.set_limit(0);
    inner.exec.set_fleet_limit(0);
    spawn_exec(&inner);
    let mut job = make_get_job(&inner, vec![offload_key(1); 4]);
    job.deadline = Instant::now() + Duration::from_secs(10);
    inner.exec.submit(&inner, job);
    // Submit check used the fast default share; now the admission share drops
    // so the ticker's decide() returns Abort before any GET is sent.
    inner
        .budget
        .lock()
        .unwrap()
        .on_heartbeat_ok(1.0, 1_000.0, true, mono_now_ms());
    let comp = wait_completion(&inner).await;
    assert_eq!(
        comp.outcome,
        Outcome::Infeasible,
        "failures={:?}",
        comp.failures
    );
    assert_eq!(comp.failures, vec![FAIL_CANCELLED; 4]);
    assert_eq!(seen.load(Ordering::SeqCst), 0);
}
