use super::*;

#[path = "read_exec.rs"]
mod read_exec_tests;
use kvs3_common::proto::Snapshot;
use kvs3_common::s3::sigv4::Credentials;
use kvs3_common::s3::GetSpec;
use kvs3_common::snapfmt::encode_snapshot_binary;
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, OnceLock};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn offload_key(i: u8) -> Vec<u8> {
    let mut v: Vec<u8> = (0..32).map(|j| i.wrapping_add(j as u8)).collect();
    v.extend_from_slice(&(i as u32).to_be_bytes());
    v
}

fn base_cfg() -> Value {
    json!({
        "endpoints": ["http://127.0.0.1:1"],
        "bucket": "kv-test-bucket",
        "region": "us-east-1",
        "catalog_url": "http://127.0.0.1:2",
        "catalog_meta_bucket": "kvcat-meta",
        "startup_probe": "warn",
        "instance_id": "inst-1",
        "namespace": {
            "model_fp": "aa",
            "hash_algo": "sha256_cbor",
            "weights_epoch": "static"
        },
        "io": {
            "threads": 1,
            "max_inflight_reads": 4,
            "max_inflight_puts": 2,
            "get_timeout_ms": 200,
            "put_timeout_ms": 300,
            "link_bytes_per_s": 1_000_000,
            "fleet_size": 1
        },
        "breaker": {"error_rate": 0.05, "p99_s": 2.0, "open_s": 30.0},
        "write_policy": {
            "static_rate_bytes_s": 1000,
            "max_pending_bytes": 1_000_000,
            "write_burst_bytes": 1_000_000
        },
        "row_bytes": 8,
        "tokens_per_chunk": 1,
        "tp_size": 1
    })
}

fn make_engine_v(cfg: Value) -> Engine {
    let we = cfg["namespace"]["weights_epoch"]
        .as_str()
        .unwrap_or("static");
    let ns = json!({
        "ns_id": "ns-placeholder",
        "fields": {
            "model_fp": "aa",
            "hash_algo": "sha256_cbor",
            "weights_epoch": we
        }
    });
    Engine::new(&cfg.to_string(), &ns.to_string(), 8).unwrap()
}

pub(crate) fn make_engine() -> Engine {
    make_engine_v(base_cfg())
}

fn make_put_job(inner: &Arc<EngineInner>, keys: Vec<Vec<u8>>) -> PutJob {
    let n = keys.len();
    let now = Instant::now();
    PutJob {
        job_id: 11,
        slots: (0..n as i32).collect(),
        keys,
        meta: (0..n)
            .map(|i| PutMetaItem {
                key: PutMetaStr::from_text(""),
                pos: i as u32,
                parent: PutMetaStr::from_text("-"),
                class: PutMetaStr::from_text("auto"),
            })
            .collect(),
        ns_id: inner.current_ns_id(),
        deadline: now + Duration::from_secs(1),
        submitted: now,
    }
}

fn make_put_job_classes(inner: &Arc<EngineInner>, keys: Vec<Vec<u8>>, classes: &[&str]) -> PutJob {
    let mut job = make_put_job(inner, keys);
    assert_eq!(job.meta.len(), classes.len());
    for (i, class) in classes.iter().enumerate() {
        job.meta[i].class = PutMetaStr::from_text(class);
    }
    job
}

fn make_get_job(inner: &Arc<EngineInner>, keys: Vec<Vec<u8>>) -> GetJob {
    let n = keys.len();
    let now = Instant::now();
    let (keys_blob, key_offsets) = pack_keys(keys);
    let (parents_blob, parent_offsets) = pack_keys(vec![Vec::new(); n]);
    GetJob {
        job_id: 5,
        req16: String::new(),
        slots: (0..n as i32).collect(),
        keys_blob,
        key_offsets,
        pos: (0..n as u32).collect(),
        parents_blob,
        parent_offsets,
        deadline: now + Duration::from_secs(5),
        submitted: now,
        remaining_bytes: (n * inner.row_bytes) as f64,
    }
}

#[derive(Clone)]
struct ReqRecord {
    method: String,
    path: String,
    body: Vec<u8>,
}

async fn read_http_request(s: &mut TcpStream) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut need: Option<usize> = None;
    loop {
        let n: usize = s.read(&mut tmp).await.unwrap_or_default();
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if need.is_none() {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..pos]);
                let cl = head
                    .lines()
                    .find_map(|l| {
                        let lower = l.to_ascii_lowercase();
                        lower
                            .split_once(':')
                            .filter(|(k, _)| k.trim() == "content-length")
                            .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                need = Some(pos + 4 + cl);
            }
        }
        if let Some(total) = need {
            if buf.len() >= total {
                break;
            }
        }
        if buf.len() > 2_000_000 {
            break;
        }
    }
    buf
}

async fn spawn_http_server<F>(handler: F) -> (String, Arc<Mutex<Vec<ReqRecord>>>)
where
    F: Fn(&ReqRecord) -> (u16, Vec<u8>) + Send + Sync + 'static,
{
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    let handler = Arc::new(handler);
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            let handler = handler.clone();
            let seen = seen2.clone();
            tokio::spawn(async move {
                let bytes = read_http_request(&mut s).await;
                let text = String::from_utf8_lossy(&bytes);
                let first = text.lines().next().unwrap_or("");
                let mut parts = first.split(' ');
                let method = parts.next().unwrap_or("").to_string();
                let path = parts.next().unwrap_or("").to_string();
                let body_len = bytes
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map(|p| p + 4)
                    .unwrap_or(bytes.len());
                let body = bytes[body_len.min(bytes.len())..].to_vec();
                let rec = ReqRecord { method, path, body };
                seen.lock().unwrap().push(rec.clone());
                let (status, resp) = handler(&rec);
                let reason = match status {
                    200 => "OK",
                    404 => "Not Found",
                    409 => "Conflict",
                    410 => "Gone",
                    500 => "Internal Server Error",
                    _ => "Status",
                };
                let head = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp.len()
                );
                let _ = s.write_all(head.as_bytes()).await;
                let _ = s.write_all(&resp).await;
            });
        }
    });
    (format!("http://{addr}"), seen)
}

fn ns_from_path(path: &str, marker: &str) -> String {
    // /v1/ns/<ns>/<marker>
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() >= 5 && parts[4] == marker {
        parts.get(3).unwrap_or(&"").to_string()
    } else {
        String::new()
    }
}

fn s3_creds() -> Credentials {
    Credentials {
        access_key_id: "ak".into(),
        secret_access_key: "sk".into(),
        session_token: None,
    }
}

async fn spawn_hanging_server() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                tokio::time::sleep(Duration::from_secs(2)).await;
            });
        }
    });
    format!("http://{addr}")
}

#[test]
fn s3_http_config_uses_io_limits() {
    let cfg = EngineConfig::parse(&base_cfg().to_string(), 8).unwrap();
    let hc = s3_http_config(&cfg);
    assert!(hc.max_idle_per_host >= cfg.io.max_inflight_reads + cfg.io.max_inflight_puts);
    assert!(hc.max_idle_per_host >= 6);
    assert_eq!(hc.max_hosts, hc.max_idle_per_host);
    assert!(hc.read_timeout >= Duration::from_millis(100));
    assert_eq!(
        hc.read_timeout,
        Duration::from_millis(cfg.io.get_timeout_ms)
    );
    assert_eq!(
        hc.write_timeout,
        Duration::from_millis(cfg.io.put_timeout_ms)
    );
    assert!(hc.connect_timeout <= Duration::from_secs(3));
    assert!(hc.keepalive);
    // io.connections is respected when it exceeds the inflight need.
    let mut cfg2 = cfg.clone();
    cfg2.io.connections = 64;
    let hc2 = s3_http_config(&cfg2);
    assert_eq!(hc2.max_idle_per_host, 64);
    // ...but never smaller than max_inflight_reads + max_inflight_puts.
    let mut cfg3 = cfg.clone();
    cfg3.io.connections = 1;
    cfg3.io.max_inflight_reads = 32;
    cfg3.io.max_inflight_puts = 3;
    let hc3 = s3_http_config(&cfg3);
    assert_eq!(hc3.max_idle_per_host, 35);
}

#[tokio::test]
async fn store_timeout_is_transient_and_counts_into_breakers() {
    let hang = spawn_hanging_server().await;
    let (kv_url, _seen) = spawn_http_server(|req| {
        if req.path.contains("/claim") {
            (200, br#"{"results":["granted"]}"#.to_vec())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    // GET timeout -> FAIL_TRANSIENT + read breaker error.
    let mut cfg = base_cfg();
    cfg["io"]["get_timeout_ms"] = json!(100);
    cfg["io"]["put_timeout_ms"] = json!(200);
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    let hc = s3_http_config(&inner.cfg);
    inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::with_http_config(
        vec![hang.clone()],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
        hc,
    )));
    let mut buf = vec![0u8; 8];
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
    *inner.slot_region.write().unwrap() = Some(region);
    let job = make_get_job(&inner, vec![offload_key(1)]);
    let comp = get::run_get_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_TRANSIENT]);
    {
        let b = inner.budget.lock().unwrap();
        assert_eq!(b.inflight_read_bytes, 0);
        assert_eq!(b.window_bytes(), 0.0);
    }
    let now_s = mono_now_ms() as f64 / 1000.0;
    // DP-06: a timeout is transient, but only final 408/429/5xx count as
    // breaker errors, so the read breaker window must stay empty here.
    assert_eq!(inner.breaker.lock().unwrap().window_counts(now_s).1, 0);

    // PUT timeout -> transient failure and write breaker error.
    let engine2 = make_engine_v({
        let mut c = base_cfg();
        c["io"]["get_timeout_ms"] = json!(100);
        c["io"]["put_timeout_ms"] = json!(250);
        c
    });
    let inner2 = engine2.inner.clone();
    inner2.ready.store(true, Ordering::SeqCst);
    let hc2 = s3_http_config(&inner2.cfg);
    {
        let mut c = inner2.control.lock().unwrap();
        c.kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
        c.s3 = Some(Arc::new(S3Store::with_http_config(
            vec![hang],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
            hc2,
        )));
    }
    let mut buf2 = vec![0u8; 8];
    let region2 = Arc::new(unsafe { SlotRegion::new(buf2.as_mut_ptr(), 1, 8) });
    *inner2.slot_region.write().unwrap() = Some(region2);
    let job2 = make_put_job(&inner2, vec![offload_key(1)]);
    let comp2 = put::run_put_job(inner2.clone(), job2).await;
    assert!(
        comp2.failures == vec![FAIL_TRANSIENT] || comp2.failures == vec![FAIL_CANCELLED],
        "unexpected {:?}",
        comp2.failures
    );
    let now_s2 = mono_now_ms() as f64 / 1000.0;
    assert!(inner2.write_breaker.lock().unwrap().window_counts(now_s2).1 >= 1);
}

#[test]
fn build_id_is_exported() {
    let id = __build_id__();
    assert!(!id.is_empty());
    assert_ne!(id, "unknown");
}

fn typed_meta(keys: &[Vec<u8>], pos: &[u32], parents: &[Vec<u8>], class: &str) -> Vec<PutMetaItem> {
    (0..keys.len())
        .map(|i| typed_put_meta_item(i, &keys[i], pos[i], &parents[i], class).unwrap())
        .collect()
}

#[test]
fn submit_put_typed_matches_legacy_json_meta_and_validates() {
    let engine = make_engine();
    let k0 = offload_key(1);
    let k1 = offload_key(2);
    let kid0 = key_id_string(&k0).unwrap();
    let kid1 = key_id_string(&k1).unwrap();
    let legacy_meta = json!([
        {"key": kid0, "pos": 4, "parent": "-", "class": "shared"},
        {"key": kid1, "pos": 8, "parent": kid0, "class": "shared"},
    ])
    .to_string();
    engine
        .submit_put(1, vec![0, 1], vec![k0.clone(), k1.clone()], &legacy_meta)
        .unwrap();
    let keys = vec![k0.clone(), k1.clone()];
    let meta = typed_meta(&keys, &[4, 8], &[Vec::new(), k0.clone()], "shared");
    let mut debt = CompletionDebt::new(engine.inner.clone(), 2, 2, JobKind::Store, Instant::now());
    engine
        .submit_put_items(2, vec![0, 1], keys, meta, &mut debt)
        .unwrap();
    debt.pay();
    {
        let q = engine.inner.queue.lock().unwrap();
        let legacy = &q.puts[0];
        let typed = &q.puts[1];
        assert_eq!(legacy.meta.len(), 2);
        assert_eq!(typed.meta, legacy.meta);
        assert_eq!(typed.meta[0].parent.as_str(), "-");
        assert_eq!(typed.meta[1].parent.as_str(), kid0);
        assert_eq!(typed.meta[0].key.as_str(), kid0);
        assert_eq!(typed.meta[1].key.as_str(), kid1);
    }
    // Default class/parent behavior matches legacy omitted fields.
    let keys0 = [k0.clone()];
    let meta3 = typed_meta(&keys0, &[4], &[Vec::new()], "auto");
    let mut debt3 = CompletionDebt::new(engine.inner.clone(), 3, 1, JobKind::Store, Instant::now());
    engine
        .submit_put_items(3, vec![0], vec![k0.clone()], meta3, &mut debt3)
        .unwrap();
    debt3.pay();
    engine
        .submit_put(
            4,
            vec![0],
            vec![k0.clone()],
            &json!([{"key": kid0, "pos": 4}]).to_string(),
        )
        .unwrap();
    {
        let q = engine.inner.queue.lock().unwrap();
        assert_eq!(q.puts[2].meta, q.puts[3].meta);
    }
    // Length mismatches are rejected by the shared validator.
    assert!(validate_typed_put_lengths(2, 1, 1, 1).is_err());
    assert!(validate_typed_put_lengths(1, 2, 1, 1).is_err());
    assert!(validate_typed_put_lengths(1, 1, 2, 1).is_err());
    assert!(validate_typed_put_lengths(1, 1, 1, 1).is_ok());
    // Invalid non-empty parent key is rejected (Python raises before submit).
    assert!(typed_put_meta_item(0, &k0, 4, b"bad", "shared").is_err());
    // Class values longer than the inline cap spill to heap losslessly.
    let long_class = "x".repeat(META_INLINE_CAP + 10);
    let long_item = typed_put_meta_item(0, &k0, 4, b"", &long_class).unwrap();
    assert!(matches!(long_item.class, PutMetaStr::Heap(_)));
    assert_eq!(long_item.class.as_str(), long_class);
    // Invalid main key matches legacy behavior: empty meta key, raw key
    // still fails with FAIL_LOCAL in run_put_job.
    let bad_keys = vec![b"bad".to_vec()];
    let bad_meta = typed_meta(&bad_keys, &[4], &[Vec::new()], "shared");
    let mut debt9 = CompletionDebt::new(engine.inner.clone(), 9, 1, JobKind::Store, Instant::now());
    engine
        .submit_put_items(9, vec![0], bad_keys, bad_meta, &mut debt9)
        .unwrap();
    debt9.pay();
    let job = {
        let mut q = engine.inner.queue.lock().unwrap();
        let typed = q.puts.pop_back().unwrap();
        assert!(typed.meta[0].key.is_empty());
        assert_eq!(typed.meta[0].parent.as_str(), "-");
        typed
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        engine.inner.ready.store(true, Ordering::SeqCst);
        let comp = put::run_put_job(engine.inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_LOCAL]);
    });
}

#[test]
fn submit_get_packed_layout_and_equivalence() {
    let k0 = offload_key(1);
    let k1 = offload_key(2);
    let n0 = k0.len() as u32;
    let n1 = k1.len() as u32;
    // Empty offsets and layouts.
    let mut kb = k0.clone();
    kb.extend_from_slice(&k1);
    let ko = vec![0u32, n0, n0 + n1];
    let pb = k0.clone();
    assert_eq!(
        validate_get_packed_layout(2, 2, kb.len(), &ko, pb.len(), &[0, n0, n0]),
        Ok(2)
    );
    assert!(validate_get_packed_layout(1, 2, kb.len(), &ko, pb.len(), &[0, n0, n0]).is_err());
    assert!(validate_get_packed_layout(2, 1, kb.len(), &ko, pb.len(), &[0, n0, n0]).is_err());
    assert!(validate_get_packed_layout(2, 2, kb.len(), &ko, pb.len(), &[0, n0]).is_err());
    assert!(validate_get_packed_layout(2, 2, kb.len(), &[1, n0, n0 + n1], 0, &[0, 0, 0]).is_err());
    assert!(validate_get_packed_layout(2, 2, kb.len(), &ko, 5, &[0, 5]).is_err());
    // Empty parent arena: all parent slices are zero-length.
    let engine = make_engine();
    engine
        .submit_get(
            10,
            vec![3, 4],
            vec![k0.clone(), k1.clone()],
            vec![4, 8],
            vec![k0.clone(), Vec::new()],
            0,
            2.0,
        )
        .unwrap();
    engine
        .enqueue_get(
            11,
            vec![3, 4],
            kb.clone(),
            ko.clone(),
            vec![4, 8],
            Vec::new(),
            vec![0, 0, 0],
            0,
            2.0,
        )
        .unwrap();
    {
        let q = engine.inner.queue.lock().unwrap();
        let legacy = &q.reads[0];
        let packed = &q.reads[1];
        assert_eq!(legacy.len(), 2);
        assert_eq!(packed.len(), 2);
        assert_eq!(packed.key(0), k0.as_slice());
        assert_eq!(packed.key(1), k1.as_slice());
        assert_eq!(legacy.parent(0), k0.as_slice());
        assert!(legacy.parent(1).is_empty());
        assert!(packed.parent(0).is_empty());
        assert!(packed.parent(1).is_empty());
        assert_eq!(legacy.slots, packed.slots);
        assert_eq!(legacy.pos, packed.pos);
        assert_eq!(legacy.remaining_bytes, packed.remaining_bytes);
        // Out-of-range indices are defensively empty.
        assert!(packed.key(9).is_empty());
        assert!(packed.parent(9).is_empty());
    }
    // Non-empty packed parent matches the legacy packed form.
    engine
        .enqueue_get(
            12,
            vec![0],
            k1.clone(),
            vec![0, n1],
            vec![8],
            k0.clone(),
            vec![0, n0],
            64,
            1.0,
        )
        .unwrap();
    {
        let q = engine.inner.queue.lock().unwrap();
        let packed = q.reads.last().unwrap();
        assert_eq!(packed.parent(0), k0.as_slice());
        assert_eq!(packed.key(0), k1.as_slice());
    }
}

#[test]
fn packed_offsets_validation() {
    assert_eq!(validate_packed_offsets(6, &[0, 2, 6]).unwrap(), 2);
    assert_eq!(validate_packed_offsets(0, &[0]).unwrap(), 0);
    assert!(validate_packed_offsets(6, &[]).is_err());
    assert!(validate_packed_offsets(6, &[1, 6]).is_err());
    assert!(validate_packed_offsets(6, &[0, 5, 4, 6]).is_err());
    assert!(validate_packed_offsets(6, &[0, 5]).is_err());
    assert!(validate_packed_offsets(6, &[0, 7]).is_err());
}

#[test]
fn packed_presence_flags_and_contiguous() {
    let k0 = offload_key(1);
    let k1 = offload_key(2);
    let k2 = offload_key(3);
    let kid0 = key_id_string(&k0).unwrap();
    let kid1 = key_id_string(&k1).unwrap();
    let kid2 = key_id_string(&k2).unwrap();
    let mut p = Presence::new();
    p.apply_add(&kid0, 1);
    p.mark_absent(&kid1, 2, 10);
    let mut blob = k0.clone();
    blob.extend_from_slice(&k1);
    let off2 = vec![0u32, k0.len() as u32, blob.len() as u32];
    assert_eq!(
        packed_present_flags(&p, &blob, &off2, 20, false).unwrap(),
        vec![1, 0]
    );
    assert_eq!(
        packed_present_flags(&p, &blob, &off2, 20, true).unwrap(),
        vec![1, 0]
    );
    assert_eq!(
        packed_absent_flags(&p, &blob, &off2, 20).unwrap(),
        vec![0, 1]
    );
    // pending write counts only for write-side queries.
    p.add_pending_write(&kid1);
    assert_eq!(
        packed_present_flags(&p, &blob, &off2, 20, false).unwrap(),
        vec![1, 0]
    );
    assert_eq!(
        packed_present_flags(&p, &blob, &off2, 20, true).unwrap(),
        vec![1, 1]
    );
    assert_eq!(
        packed_contiguous_present(&p, &blob, &off2, 0, 20).unwrap(),
        1
    );
    assert_eq!(
        packed_contiguous_present(&p, &blob, &off2, 1, 20).unwrap(),
        0
    );
    // Three keys contiguous from 0.
    let mut blob3 = blob.clone();
    blob3.extend_from_slice(&k2);
    let off3 = vec![
        0u32,
        k0.len() as u32,
        (k0.len() + k1.len()) as u32,
        blob3.len() as u32,
    ];
    p.apply_add(&kid1, 3);
    p.apply_add(&kid2, 4);
    assert_eq!(
        packed_contiguous_present(&p, &blob3, &off3, 0, 20).unwrap(),
        3
    );
    // Invalid offsets return Err (mapped to PyValueError at FFI).
    assert!(packed_present_flags(&p, &blob3, &off3[..2], 20, false).is_err());
    assert!(packed_absent_flags(&p, &blob3, &[0, 999], 20).is_err());
    assert!(packed_contiguous_present(&p, &blob3, &[1, 2], 0, 20).is_err());
    // Existing single-key APIs still work with stack formatting.
    let engine = make_engine();
    {
        let mut pr = engine.inner.presence.write().unwrap();
        pr.apply_add(&kid0, 1);
    }
    assert!(engine.maybe_present(&k0));
    assert!(engine.maybe_present_for_write(&k0));
    assert!(!engine.is_absent(&k0));
    engine.mark_absent(vec![k0.clone()]);
    assert!(engine.is_absent(&k0));
    engine.note_frontier(vec![k0.clone()], "req");
    assert_eq!(engine.frontier_count(&k0), 1);
    assert_eq!(engine.inner.frontier.len(), 1);
}

#[test]
fn can_switch_requires_drain_after_new_epoch_and_version_confirmation() {
    // Drained at epoch 1, target epoch 2: unrelated sleep+reset+bump must
    // not switch (R2-28).
    let drained_old = Some((1u64, "g1".to_string()));
    assert!(!can_switch_to_target(2, "g2", &drained_old, false, true));
    let drained_new = Some((2u64, "g2".to_string()));
    assert!(can_switch_to_target(2, "g2", &drained_new, false, true));
    // Generation mismatch on the same epoch is not a match.
    assert!(!can_switch_to_target(2, "g3", &drained_new, false, true));
    // With weights_version_file configured, version must confirm.
    let some = Some((1u64, "g1".to_string()));
    assert!(!can_switch_to_target(2, "g2", &some, true, false));
    assert!(can_switch_to_target(2, "g2", &some, true, true));
    assert!(!can_switch_to_target(2, "g2", &None, true, true));
}

#[test]
fn fence_records_observed_epoch_and_is_not_sticky() {
    let mut cfg = base_cfg();
    cfg["namespace"]["weights_epoch"] = json!("fenced");
    let engine = make_engine_v(cfg);
    {
        let mut c = engine.inner.control.lock().unwrap();
        c.observed_epoch = 1;
        c.observed_generation = "g1".into();
        c.local_epoch = 1;
        c.local_generation = "g1".into();
        c.fenced = true;
    }
    engine.fence();
    {
        let c = engine.inner.control.lock().unwrap();
        assert!(c.fenced);
        assert_eq!(c.drained_for, Some((1, "g1".to_string())));
        assert_eq!(c.drain_counter, 1);
    }
    // New epoch observed after the drain is not permitted yet.
    let c = engine.inner.control.lock().unwrap();
    assert!(!can_switch_to_target(2, "g2", &c.drained_for, false, true));
    drop(c);
    engine.fence_for_epoch(2, Some("g2"));
    {
        let c = engine.inner.control.lock().unwrap();
        assert_eq!(c.drained_for, Some((2, "g2".to_string())));
        assert!(can_switch_to_target(2, "g2", &c.drained_for, false, true));
    }
    assert_eq!(engine.observed_epoch(), (2, "g2".to_string()));
}

#[test]
fn stats_map_exports_operator_gauges() {
    let engine = make_engine();
    let stats = engine.inner.stats_map();
    for key in [
        "breaker_state",
        "breaker_write_state",
        "fenced",
        "miss_only",
        "none_hash_mismatch",
        "read_enabled",
        "write_enabled",
        "ready",
        "mac_enabled",
        "config_error",
        "switch_pending",
        "switch_attempts",
        "frontier_counts_len",
        "pending_publishes_len",
        "pending_releases_len",
        "report_buf_access_len",
        "report_access_dropped",
        "report_buf_absent_len",
        "report_buf_corrupt_len",
        "report_buf_frontier_len",
        "key_cooldown",
        "numa_bind_failures",
        "read_demand_bytes_per_s",
        "queued_read_bytes",
        "write_budget_denied",
        "write_budget_refunded_bytes",
        "write_budget_enforced",
        "presence_adds_len",
        "presence_removes_len",
        "presence_tentative_len",
        "dropped_publishes_stale_ns",
        "dropped_publishes_queue_full",
        "put_attempts",
        "put_attempt_bytes",
        "put_orphan_bytes",
        "put_physical_wa",
        "put_temp_objects",
        "put_durable_objects",
    ] {
        assert!(stats.contains_key(key), "missing stats key {key}");
    }
    assert_eq!(stats.get("put_physical_wa"), Some(&0.0));
}

#[test]
fn verify_nonehash_mismatch_keeps_miss_only_and_exports_gauge() {
    let engine = make_engine();
    engine.verify_nonehash(b"seed-one");
    assert!(engine.inner.nh_dirty.load(Ordering::SeqCst));
    let fp1 = engine.inner.ns.read().unwrap().none_hash_fp().unwrap();
    engine.verify_nonehash(b"seed-two");
    let ctrl = engine.inner.control.lock().unwrap();
    assert!(ctrl.none_hash_mismatch);
    assert_ne!(
        engine.inner.block.load(Ordering::Relaxed) & BLOCK_NONE_HASH,
        0
    );
    drop(ctrl);
    assert_eq!(
        engine.inner.stats_map().get("none_hash_mismatch"),
        Some(&1.0)
    );
    // Existing fingerprint was not overwritten.
    assert_eq!(engine.inner.ns.read().unwrap().none_hash_fp().unwrap(), fp1);
    // Empty value keeps the NONE_HASH bit too.
    engine.verify_nonehash(b"");
    assert_ne!(
        engine.inner.block.load(Ordering::Relaxed) & BLOCK_NONE_HASH,
        0
    );
    // Matching again clears only the mismatch bit.
    engine.verify_nonehash(b"seed-one");
    let ctrl = engine.inner.control.lock().unwrap();
    assert!(!ctrl.none_hash_mismatch);
    assert_eq!(
        engine.inner.block.load(Ordering::Relaxed) & BLOCK_NONE_HASH,
        0
    );
}

#[test]
fn epoch_recompute_clears_old_none_hash_fp_for_reconfirmation() {
    let mut ns = NsInfo::parse(
            r#"{"ns_id":"old","fields":{"weights_epoch":"fenced","model_fp":"aa","none_hash_fp":"ab"}}"#,
        )
        .unwrap();
    assert_eq!(ns.none_hash_fp().as_deref(), Some("ab"));
    let new_id = ns.recompute_for_epoch_gen(4, "gen-x");
    assert_ne!(new_id, "old");
    assert_eq!(ns.none_hash_fp(), None);
    assert_eq!(ns.fields["weights_epoch"], json!("fenced:4"));
    assert_eq!(ns.fields["kvcat_generation"], json!("gen-x"));
    assert!(engine_epoch_field_ok(&ns));
}

fn engine_epoch_field_ok(ns: &NsInfo) -> bool {
    ns.fields["weights_epoch"] == json!("fenced:4")
}

#[tokio::test]
async fn expire_queued_cancels_and_releases_accounting() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    let k = offload_key(1);
    let kid = key_id_string(&k).unwrap();
    {
        let mut p = inner.presence.write().unwrap();
        p.add_pending_write(&kid);
    }
    inner.budget.lock().unwrap().inflight_write_bytes = 8;
    let mut put = make_put_job(&inner, vec![k.clone()]);
    put.deadline = Instant::now() - Duration::from_millis(1);
    let mut get = make_get_job(&inner, vec![k]);
    get.deadline = Instant::now() - Duration::from_millis(1);
    {
        let mut q = inner.queue.lock().unwrap();
        q.puts.push_back(put);
        q.reads.push(get);
    }
    let n = expire_queued(&inner, Instant::now());
    assert_eq!(n, 2);
    assert_eq!(inner.budget.lock().unwrap().inflight_write_bytes, 0);
    assert!(!inner
        .presence
        .read()
        .unwrap()
        .maybe_present_for_write(&kid, 0));
    let comps: Vec<Completion> = engine.poll();
    assert_eq!(comps.len(), 2);
    let now_abs = mono_finished_at();
    for c in &comps {
        assert!(!c.ok.iter().any(|b| *b));
        assert!(c.failures.iter().all(|f| *f == FAIL_CANCELLED));
        // DP-01: finished_at is absolute CLOCK_MONOTONIC seconds, same
        // domain as Python time.monotonic().
        assert!(
            (c.finished_at - now_abs).abs() < 5.0,
            "finished_at={} now={}",
            c.finished_at,
            now_abs
        );
        assert_eq!(c.outcome, Outcome::QueueExpired);
        assert_eq!(c.service_seconds, 0.0);
        assert!((c.queue_seconds - c.seconds).abs() < 1e-6);
    }
}

#[tokio::test]
async fn dispatcher_selects_multiple_read_jobs_and_aged_writes() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    {
        let mut q = inner.queue.lock().unwrap();
        for i in 0..4u8 {
            let mut j = make_get_job(&inner, vec![offload_key(i + 1)]);
            j.remaining_bytes = 128.0 * 8.0;
            q.reads.push(j);
        }
    }
    let now = Instant::now();
    // Four read jobs can all be dispatched concurrently (no job-level cap).
    for _ in 0..4 {
        let next = {
            let mut q = inner.queue.lock().unwrap();
            select_next_job(&inner, &mut q, now, true, true, true)
        };
        assert!(matches!(next, Some(Ok(_))));
    }
    assert_eq!(inner.queue.lock().unwrap().active_reads, 4);
    // Fresh PUT yields to queued reads; aged PUT starts even with reads.
    let put = make_put_job(&inner, vec![offload_key(9)]);
    let mut read = make_get_job(&inner, vec![offload_key(10)]);
    read.remaining_bytes = 8.0;
    {
        let mut q = inner.queue.lock().unwrap();
        q.puts.push_back(put);
        q.reads.push(read);
    }
    let next = {
        let mut q = inner.queue.lock().unwrap();
        select_next_job(&inner, &mut q, Instant::now(), true, true, true)
    };
    assert!(
        matches!(next, Some(Ok(_))),
        "fresh put must not starve reads"
    );
    {
        let mut q = inner.queue.lock().unwrap();
        q.puts.front_mut().unwrap().submitted = Instant::now() - Duration::from_secs(2);
        let aged = select_next_job(&inner, &mut q, Instant::now(), true, true, true);
        assert!(matches!(aged, Some(Err(_))), "aged put should start");
    }
    // Fresh read is still selected when write_gate is false.
    {
        let mut q = inner.queue.lock().unwrap();
        let mut read2 = make_get_job(&inner, vec![offload_key(11)]);
        read2.remaining_bytes = 8.0;
        q.reads.push(read2);
        let next = select_next_job(&inner, &mut q, Instant::now(), true, true, false);
        assert!(matches!(next, Some(Ok(_))));
    }
}

#[tokio::test]
async fn fail_queued_puts_skips_and_releases_budget() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    let k = offload_key(1);
    let kid = key_id_string(&k).unwrap();
    {
        let mut p = inner.presence.write().unwrap();
        p.add_pending_write(&kid);
    }
    inner.budget.lock().unwrap().inflight_write_bytes = 8;
    {
        let mut q = inner.queue.lock().unwrap();
        q.puts.push_back(make_put_job(&inner, vec![k]));
    }
    assert_eq!(fail_queued_puts(&inner, FAIL_SKIPPED), 1);
    assert_eq!(inner.budget.lock().unwrap().inflight_write_bytes, 0);
    assert!(!inner
        .presence
        .read()
        .unwrap()
        .maybe_present_for_write(&kid, 0));
    let comps = engine.poll();
    assert_eq!(comps.len(), 1);
    assert!(comps[0].failures.iter().all(|f| *f == FAIL_SKIPPED));
    // Write gate is false until the engine is ready.
    assert!(!inner.write_gate_ready());
}

#[tokio::test]
async fn run_get_job_stops_on_breaker_open_and_first_failure() {
    let mut cfg = base_cfg();
    cfg["io"]["max_inflight_reads"] = json!(1);
    let engine = make_engine_v(cfg.clone());
    let inner = engine.inner.clone();
    inner
        .breaker
        .lock()
        .unwrap()
        .open(mono_now_ms() as f64 / 1000.0);
    let job = make_get_job(&inner, vec![offload_key(1), offload_key(2), offload_key(3)]);
    let comp = get::run_get_job(inner.clone(), job).await;
    assert!(comp.failures.iter().all(|f| *f == FAIL_CANCELLED));
    assert_eq!(inner.budget.lock().unwrap().inflight_read_bytes, 0);

    let engine2 = make_engine_v(cfg);
    let inner2 = engine2.inner.clone();
    let job2 = make_get_job(
        &inner2,
        vec![offload_key(1), offload_key(2), offload_key(3)],
    );
    let comp2 = get::run_get_job(inner2.clone(), job2).await;
    // No slot region: first item fails locally, remaining items are never issued.
    assert_eq!(comp2.failures[0], FAIL_LOCAL);
    assert!(comp2.failures[1..].iter().all(|f| *f == FAIL_CANCELLED));
    assert_eq!(comp2.bytes, 0);
}

#[tokio::test]
async fn run_put_job_write_not_ready_skips_and_cancel_not_breaker_sample() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    let job = make_put_job(&inner, vec![offload_key(1)]);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_SKIPPED]);
    let now_s = mono_now_ms() as f64 / 1000.0;
    assert_eq!(
        inner.write_breaker.lock().unwrap().window_counts(now_s).1,
        0
    );

    let engine2 = make_engine();
    let inner2 = engine2.inner.clone();
    inner2.ready.store(true, Ordering::SeqCst);
    inner2.closed.store(true, Ordering::SeqCst);
    let job2 = make_put_job(&inner2, vec![offload_key(1)]);
    let comp2 = put::run_put_job(inner2.clone(), job2).await;
    assert_eq!(comp2.failures, vec![FAIL_CANCELLED]);
    let now_s = mono_now_ms() as f64 / 1000.0;
    // DP-02: cancellation is not a write-breaker sample.
    assert_eq!(
        inner2.write_breaker.lock().unwrap().window_counts(now_s).1,
        0
    );
    assert!(inner2.metrics.write_rows_cancelled.load(Ordering::Relaxed) >= 1);
}

#[tokio::test]
async fn run_put_job_claim_busy_tombstoned_skips_and_granted_releases() {
    let (url, _seen) = spawn_http_server(|req| {
        if req.path.contains("/claim") {
            (
                200,
                br#"{"results":["busy","tombstoned","granted"]}"#.to_vec(),
            )
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    inner.control.lock().unwrap().kvcat = Some(Arc::new(KvcatClient::new(&url, None)));
    let keys = vec![offload_key(1), offload_key(2), offload_key(3)];
    let job = make_put_job(&inner, keys);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures[0], FAIL_SKIPPED);
    assert_eq!(comp.failures[1], FAIL_SKIPPED);
    // Granted key had no slot region -> FAIL_LOCAL and must be queued for release.
    assert_eq!(comp.failures[2], FAIL_LOCAL);
    let now_s = mono_now_ms() as f64 / 1000.0;
    assert_eq!(
        inner.write_breaker.lock().unwrap().window_counts(now_s).1,
        0
    );
    let pending = inner.control.lock().unwrap().pending_releases.len();
    assert_eq!(pending, 1);
}

#[tokio::test]
async fn run_put_job_claim_unavailable_skipped_with_best_effort_release() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    inner.control.lock().unwrap().kvcat =
        Some(Arc::new(KvcatClient::new("http://127.0.0.1:1", None)));
    let keys = vec![offload_key(1), offload_key(2)];
    let job = make_put_job(&inner, keys);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert!(comp.failures.iter().all(|f| *f == FAIL_SKIPPED));
    assert_eq!(inner.control.lock().unwrap().pending_releases.len(), 2);
}

#[tokio::test]
async fn run_put_job_success_completes_before_async_publish() {
    let (kv_url, _kvseen) = spawn_http_server(|req| {
        if req.path.contains("/claim") {
            (200, br#"{"results":["granted"]}"#.to_vec())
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
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    {
        let mut c = inner.control.lock().unwrap();
        c.kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
        c.s3 = Some(Arc::new(S3Store::new(
            vec![s3_url],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
    }
    let mut buf = vec![0u8; 8];
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
    *inner.slot_region.write().unwrap() = Some(region);
    let job = make_put_job(&inner, vec![offload_key(1)]);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(comp.bytes, 8);
    // The job returns its completion to the dispatcher (the sole pusher,
    // preventing duplicate completions) while publish is deferred and
    // queued for the background publish loop.
    assert!(engine.poll().is_empty());
    assert_eq!(inner.control.lock().unwrap().pending_publishes.len(), 1);
    assert!(s3seen.lock().unwrap().iter().any(|r| r.method == "PUT"));
}

#[tokio::test]
async fn s3_startup_probe_warn_vs_fail_and_config_error() {
    let (url, _seen) =
        spawn_http_server(|_req| (403, b"<Error><Code>AccessDenied</Code></Error>".to_vec())).await;
    let mut cfg = base_cfg();
    cfg["startup_probe"] = json!("warn");
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    let s3 = Arc::new(S3Store::new(
        vec![url.clone()],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    ));
    assert!(run_startup_probe(&inner, &s3).await.is_ok());
    assert!(inner.metrics.config_error_count() >= 1);

    let (url2, _seen2) =
        spawn_http_server(|_req| (403, b"<Error><Code>AccessDenied</Code></Error>".to_vec())).await;
    let mut cfg2 = base_cfg();
    cfg2["startup_probe"] = json!("fail");
    let engine2 = make_engine_v(cfg2);
    let inner2 = engine2.inner.clone();
    let s3b = Arc::new(S3Store::new(
        vec![url2],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    ));
    assert!(run_startup_probe(&inner2, &s3b).await.is_err());
}

#[test]
fn mac_key_file_validation_and_stats_gauge() {
    let base = std::path::PathBuf::from("/tmp/opencode");
    let _ = std::fs::create_dir_all(&base);
    let path = base.join(format!("kvs3-mac-{}.key", std::process::id()));
    std::fs::write(
        &path,
        "secret-mac
",
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut cfg = base_cfg();
    cfg["mac_key_file"] = json!(path.to_string_lossy());
    let engine = make_engine_v(cfg.clone());
    assert_eq!(engine.inner.stats_map().get("mac_enabled"), Some(&1.0));
    assert_eq!(
        engine.inner.control.lock().unwrap().mac_key.as_deref(),
        Some(b"secret-mac".as_slice())
    );
    assert_eq!(
        engine.inner.control.lock().unwrap().mac_key_derived,
        Some(kvs3_common::xxh3::kv_mac_key_from_secret(b"secret-mac"))
    );
    // Invalid permissions rejected (no silent fallback).
    let parsed = EngineConfig::parse(&cfg.to_string(), 8).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(load_mac_key(&parsed).is_err());
    // Empty file rejected.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(&path, "   ").unwrap();
    assert!(load_mac_key(&parsed).is_err());
    // Missing file rejected.
    let _ = std::fs::remove_file(&path);
    assert!(load_mac_key(&parsed).is_err());
    // Non-file rejected.
    let dir = base.join(format!("kvs3-macdir-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let mut cfg_dir = cfg.clone();
    cfg_dir["mac_key_file"] = json!(dir.to_string_lossy());
    let parsed_dir = EngineConfig::parse(&cfg_dir.to_string(), 8).unwrap();
    assert!(load_mac_key(&parsed_dir).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn credentials_file_reloads_from_disk() {
    let base = std::path::PathBuf::from("/tmp/opencode");
    let _ = std::fs::create_dir_all(&base);
    let path = base.join(format!("kvs3-creds-{}.json", std::process::id()));
    std::fs::write(
        &path,
        r#"{"access_key_id":"ak1","secret_access_key":"sk1","session_token":null}"#,
    )
    .unwrap();
    let mut c = base_cfg();
    c["credentials_file"] = json!(path.to_string_lossy());
    let engine = make_engine_v(c);
    let inner = engine.inner.clone();
    let creds1 = load_credentials(&inner.cfg).unwrap();
    assert_eq!(creds1.access_key_id, "ak1");
    std::fs::write(
        &path,
        r#"{"access_key_id":"ak2","secret_access_key":"sk2","session_token":"tok"}"#,
    )
    .unwrap();
    let creds2 = load_credentials(&inner.cfg).unwrap();
    assert_eq!(creds2.access_key_id, "ak2");
    assert_eq!(creds2.session_token.as_deref(), Some("tok"));
    let s3 = refresh_s3_credentials(&inner).unwrap();
    assert!(Arc::ptr_eq(
        &s3,
        inner.control.lock().unwrap().s3.as_ref().unwrap()
    ));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn apply_decoded_snapshot_builds_fuse16_filter() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    let k = offload_key(7);
    let kid = key_id_string(&k).unwrap();
    let filter = Fuse16::build(&[kid.as_bytes().to_vec()]).unwrap();
    let snap = Snapshot {
        ns: inner.current_ns_id(),
        seq: 42,
        keys: 1,
        filter: Some(filter.to_snapshot()),
        built_at_ms: 0,
    };
    let bin = encode_snapshot_binary(&snap).unwrap();
    let decoded = kvs3_common::snapfmt::decode_snapshot_bytes(&bin).unwrap();
    inner.apply_decoded_snapshot(decoded).unwrap();
    assert_eq!(inner.control.lock().unwrap().seq, 42);
    assert!(engine.maybe_present(&k));
    // Legacy JSON snapshot path still works too.
    let snap2 = Snapshot {
        ns: inner.current_ns_id(),
        seq: 43,
        keys: 0,
        filter: None,
        built_at_ms: 0,
    };
    inner.apply_snapshot(&snap2);
    assert_eq!(inner.control.lock().unwrap().seq, 43);
    assert!(!engine.maybe_present(&k));
}

#[tokio::test]
async fn fetch_snapshot_prefers_kvcat_then_new_s3_partition() {
    let ns_id = "ns-placeholder";
    let k = offload_key(3);
    let kid = key_id_string(&k).unwrap();
    let filter = Fuse16::build(&[kid.as_bytes().to_vec()]).unwrap();
    let snap = Snapshot {
        ns: ns_id.into(),
        seq: 9,
        keys: 1,
        filter: Some(filter.to_snapshot()),
        built_at_ms: 0,
    };
    let bin = encode_snapshot_binary(&snap).unwrap();
    let (kv_url, _kvseen) = spawn_http_server(|_| (404, b"{\"error\":\"no\"}".to_vec())).await;
    let new_partition = format!("kvcat-meta/kv-test-bucket/{ns_id}/snap-latest");
    let bin2 = bin.clone();
    let partition2 = new_partition.clone();
    let (s3_url, s3seen) = spawn_http_server(move |req| {
        if req.path.contains(&partition2) {
            (200, bin2.clone())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let engine = make_engine();
    let inner = engine.inner.clone();
    let kvcat = Arc::new(KvcatClient::new(&kv_url, None));
    let s3 = Arc::new(S3Store::new(
        vec![s3_url],
        &inner.cfg.catalog_meta_bucket,
        "us-east-1",
        s3_creds(),
    ));
    let decoded = fetch_snapshot(&inner, &kvcat, &s3, ns_id, true)
        .await
        .unwrap();
    assert_eq!(decoded.seq, 9);
    inner.apply_decoded_snapshot(decoded).unwrap();
    assert!(engine.maybe_present(&k));
    let seen = s3seen.lock().unwrap();
    assert!(!seen.is_empty());
    // New bucket-partitioned key is attempted first.
    assert!(seen[0].path.contains(&new_partition));
}

#[tokio::test]
async fn initial_init_fenced_and_drain_fence_preservation() {
    // Fenced init: fetches epoch+generation, recomputes ns, clears fenced.
    let (kv_url, seen) = spawn_http_server(|req| {
        if req.path.starts_with("/v1/epoch") {
            return (200, br#"{"epoch":3,"generation":"gen3"}"#.to_vec());
        }
        if req.path.ends_with("/snapshot") {
            let ns = ns_from_path(&req.path, "snapshot");
            let body = format!(r#"{{"ns":"{ns}","seq":7,"keys":0,"filter":null,"built_at_ms":0}}"#);
            return (200, body.into_bytes());
        }
        if req.path.ends_with("/register") {
            return (200, br#"{"status":"ok"}"#.to_vec());
        }
        (404, b"{}".to_vec())
    })
    .await;
    let (s3_url, _s3seen) =
        spawn_http_server(|_| (200, b"<ListBucketResult></ListBucketResult>".to_vec())).await;
    let mut cfg = base_cfg();
    cfg["catalog_url"] = json!(kv_url);
    cfg["endpoints"] = json!([s3_url.clone()]);
    cfg["namespace"]["weights_epoch"] = json!("fenced");
    let engine = make_engine_v(cfg.clone());
    let inner = engine.inner.clone();
    inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
        vec![s3_url],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    )));
    initial_init(&inner).await.unwrap();
    assert!(inner.ready.load(Ordering::SeqCst));
    {
        let c = inner.control.lock().unwrap();
        assert_eq!(c.local_epoch, 3);
        assert_eq!(c.local_generation, "gen3");
        assert!(!c.fenced);
        assert!(c.drained_for.is_none());
    }
    let expected_id = {
        let mut ns = NsInfo::parse(
                r#"{"ns_id":"ns-placeholder","fields":{"weights_epoch":"fenced","model_fp":"aa","hash_algo":"sha256_cbor"}}"#,
            )
            .unwrap();
        ns.recompute_for_epoch_gen(3, "gen3")
    };
    assert_eq!(inner.current_ns_id(), expected_id);
    {
        let seen = seen.lock().unwrap();
        assert!(seen.iter().any(|r| r.path.ends_with("/register")
            && String::from_utf8_lossy(&r.body).contains("\"bucket\"")));
    }

    // Drain raised during init must be preserved (R2-05).
    let (kv_url2, _seen2) = spawn_http_server(|req| {
        if req.path.ends_with("/snapshot") {
            let ns = ns_from_path(&req.path, "snapshot");
            let body = format!(r#"{{"ns":"{ns}","seq":1,"keys":0,"filter":null,"built_at_ms":0}}"#);
            return (200, body.into_bytes());
        }
        if req.path.ends_with("/register") {
            return (200, br#"{"status":"ok"}"#.to_vec());
        }
        (404, b"{}".to_vec())
    })
    .await;
    let (s3_url2, _s3seen2) =
        spawn_http_server(|_| (200, b"<ListBucketResult></ListBucketResult>".to_vec())).await;
    let mut cfg2 = base_cfg();
    cfg2["catalog_url"] = json!(kv_url2);
    cfg2["endpoints"] = json!([s3_url2.clone()]);
    let engine2 = make_engine_v(cfg2);
    let inner2 = engine2.inner.clone();
    inner2.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
        vec![s3_url2],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    )));
    {
        let mut c = inner2.control.lock().unwrap();
        c.drain_counter = 1;
        c.drained_for = Some((0, String::new()));
    }
    initial_init(&inner2).await.unwrap();
    assert!(inner2.ready.load(Ordering::SeqCst));
    assert!(inner2.control.lock().unwrap().fenced);
}

#[tokio::test]
async fn attempt_switch_two_phase_failure_keeps_old_ns_then_retries() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls2 = calls.clone();
    let (kv_url, _seen) = spawn_http_server(move |req| {
        if req.path.ends_with("/register") {
            let n = calls2.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                return (500, b"{}".to_vec());
            }
            return (200, br#"{"status":"ok"}"#.to_vec());
        }
        if req.path.ends_with("/snapshot") {
            let ns = ns_from_path(&req.path, "snapshot");
            let body = format!(r#"{{"ns":"{ns}","seq":9,"keys":0,"filter":null,"built_at_ms":0}}"#);
            return (200, body.into_bytes());
        }
        (404, b"{}".to_vec())
    })
    .await;
    let mut cfg = base_cfg();
    cfg["namespace"]["weights_epoch"] = json!("fenced");
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    {
        let mut ns = inner.ns.write().unwrap();
        ns.recompute_for_epoch_gen(1, "g1");
    }
    {
        let mut c = inner.control.lock().unwrap();
        c.local_epoch = 1;
        c.local_generation = "g1".into();
        c.observed_epoch = 1;
        c.observed_generation = "g1".into();
        c.fenced = true;
        c.drained_for = Some((2, "g2".into()));
        c.kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
        c.s3 = Some(Arc::new(S3Store::new(
            vec!["http://127.0.0.1:1".into()],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
    }
    let old_ns = inner.current_ns_id();
    inner.control.lock().unwrap().none_hash_mismatch = true;
    inner.set_block_bit(BLOCK_NONE_HASH, true);
    // First attempt fails at register: old ns/local epoch unchanged.
    assert!(attempt_switch(&inner, 2, "g2").await.is_err());
    assert_eq!(inner.current_ns_id(), old_ns);
    {
        let c = inner.control.lock().unwrap();
        assert_eq!(c.local_epoch, 1);
        assert_eq!(c.local_generation, "g1");
        assert!(c.fenced);
    }
    // Next attempt retries and commits atomically.
    let keep = attempt_switch(&inner, 2, "g2").await.unwrap();
    assert!(!keep);
    {
        let c = inner.control.lock().unwrap();
        assert_eq!(c.local_epoch, 2);
        assert_eq!(c.local_generation, "g2");
        assert!(!c.fenced);
        assert!(c.drained_for.is_none());
        assert_eq!(c.seq, 9);
        assert!(!c.none_hash_mismatch);
    }
    assert_eq!(inner.block.load(Ordering::SeqCst) & BLOCK_NONE_HASH, 0);
    let expected_id = {
        let mut ns = NsInfo::parse(
                r#"{"ns_id":"ns-placeholder","fields":{"weights_epoch":"fenced","model_fp":"aa","hash_algo":"sha256_cbor"}}"#,
            )
            .unwrap();
        ns.recompute_for_epoch_gen(2, "g2")
    };
    assert_eq!(inner.current_ns_id(), expected_id);
    // Previous ns is gone; new ns allows re-confirming none_hash.
    engine.verify_nonehash(b"new-seed");
    assert_eq!(
        engine.inner.block.load(Ordering::Relaxed) & BLOCK_NONE_HASH,
        0
    );
}

#[test]
fn current_ns_id_returns_actual_namespace_while_fenced() {
    let mut cfg = base_cfg();
    cfg["namespace"]["weights_epoch"] = json!("fenced");
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    inner.control.lock().unwrap().fenced = true;
    let expected = {
        let mut ns = inner.ns.write().unwrap();
        ns.recompute_for_epoch(7)
    };
    assert_eq!(inner.current_ns_id(), expected);
    assert_ne!(inner.current_ns_id(), "ns-placeholder");
}

#[tokio::test]
async fn st1_bounds_keep_control_maps_bounded() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    // DP-02: frontier table is two-gen bounded (GEN_CAP each) and the
    // report outbox is bounded to 4096 entries with dropped accounting.
    for i in 0..(frontier::FRONTIER_OUTBOX_CAP + 10) {
        let mut key = offload_key((i % 199) as u8);
        key[..4].copy_from_slice(&(i as u32).to_le_bytes());
        inner.note_frontier_raw(&key, "req");
    }
    assert_eq!(inner.metrics.frontier_dropped.load(Ordering::Relaxed), 10);
    assert_eq!(inner.frontier.len(), frontier::FRONTIER_OUTBOX_CAP + 10);
    // pending_publishes bounded to 4096 with dropped counter.
    let objs: Vec<ObjMeta> = (0..(PENDING_PUBLISHES_CAP + 5))
        .map(|i| ObjMeta {
            key: format!("k{i}"),
            len: 8,
            pos: 0,
            parent: "-".into(),
            class: "auto".into(),
            xxh3: "00".into(),
            durability: String::new(),
            seg: String::new(),
            seg_off: 0,
            mac: String::new(),
        })
        .collect();
    inner.enqueue_publishes("ns-x", objs);
    assert_eq!(
        inner.control.lock().unwrap().pending_publishes.len(),
        PENDING_PUBLISHES_CAP
    );
    assert_eq!(inner.metrics.dropped_publishes.load(Ordering::Relaxed), 5);
    assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 40);
    // report_buf bounded; access has a larger per-second cap and overflow
    // is accounted rather than silently dropped.
    for i in 0..(REPORT_ACCESS_CAP + 10) {
        let k = offload_key((i % 199) as u8);
        inner.queue_access_raw(&k);
    }
    for i in 0..(REPORT_BUF_CAP + 10) {
        inner.queue_absent(&format!("k{i}"), "404");
        inner.queue_corrupt(&format!("k{i}"), "len");
    }
    assert_eq!(
        inner.metrics.report_access_dropped.load(Ordering::Relaxed),
        10
    );
    let c = inner.control.lock().unwrap();
    assert_eq!(c.report_buf.access.len(), REPORT_ACCESS_CAP);
    assert_eq!(c.report_buf.absent.len(), REPORT_BUF_CAP);
    assert_eq!(c.report_buf.corrupt.len(), REPORT_BUF_CAP);
    drop(c);
    assert!(inner.stats_map().contains_key("report_access_dropped"));
}

#[test]
fn queue_access_raw_roundtrips_and_counts_short_key_drop() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    let k = offload_key(42);
    let kid = key_id_string(&k).unwrap();
    inner.queue_access_raw(&k);
    {
        let c = inner.control.lock().unwrap();
        assert_eq!(c.report_buf.access.len(), 1);
        assert_eq!(access_report_kids(&c.report_buf.access), vec![kid.clone()]);
    }
    assert_eq!(
        inner.metrics.report_access_dropped.load(Ordering::Relaxed),
        0
    );
    // Keys shorter than 4 bytes cannot be represented; accounted as dropped.
    inner.queue_access_raw(&[1, 2, 3]);
    assert_eq!(
        inner.metrics.report_access_dropped.load(Ordering::Relaxed),
        1
    );
    assert_eq!(inner.control.lock().unwrap().report_buf.access.len(), 1);
    assert_eq!(
        inner.stats_map().get("report_buf_access_len").copied(),
        Some(1.0)
    );
}

#[test]
fn report_failure_requeue_access_keys_respects_cap_and_counts_dropped() {
    let pk = PresKey::from_raw_bytes(&offload_key(5)).unwrap();
    let mut buf = ReportBuffer {
        access: vec![pk.clone(); REPORT_ACCESS_CAP - 2],
        ..Default::default()
    };
    let dropped = requeue_access_keys(&mut buf, vec![pk.clone(); 5]);
    assert_eq!(dropped, 3);
    assert_eq!(buf.access.len(), REPORT_ACCESS_CAP);
    // Non-full requeue preserves order and converts back to kid strings.
    let mut buf2 = ReportBuffer::default();
    let keys: Vec<PresKey> = (1..=3u8)
        .map(|i| PresKey::from_raw_bytes(&offload_key(i)).unwrap())
        .collect();
    let expected = access_report_kids(&keys);
    assert_eq!(requeue_access_keys(&mut buf2, keys), 0);
    assert_eq!(buf2.access.len(), 3);
    assert_eq!(access_report_kids(&buf2.access), expected);
}
#[test]
fn lookup_probe_flags_and_zero_alloc_cooldown_check() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    let k = offload_key(9);
    let kid = key_id_string(&k).unwrap();
    assert_eq!(engine.lookup_probe(&k), 0);
    assert_eq!(engine.lookup_probe(&[1, 2, 3]), 0);
    inner.presence.write().unwrap().apply_add(&kid, 1);
    assert_eq!(engine.lookup_probe(&k) & 1, 1);
    inner.presence.write().unwrap().mark_cooldown(
        &kid,
        mono_now_ms(),
        KEY_COOLDOWN_DEFAULT_MS,
        "parent",
    );
    assert_eq!(engine.lookup_probe(&k) & 4, 4);
    inner
        .presence
        .write()
        .unwrap()
        .mark_absent(&kid, 0, mono_now_ms());
    let flags = engine.lookup_probe(&k);
    // is_absent overrides maybe_present, while cooldown is orthogonal.
    assert_eq!(flags & 1, 0);
    assert_ne!(flags & 2, 0);
    assert_ne!(flags & 4, 0);
    assert!(inner.presence.read().unwrap().has_cooldown(&kid));
    inner.presence.write().unwrap().clear_cooldown(&kid);
    assert!(!inner.presence.read().unwrap().has_cooldown(&kid));
    assert_eq!(engine.lookup_probe(&k) & 4, 0);
}

#[test]
fn lookup_probe_tentative_flag_and_delta_apply() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    let k = offload_key(13);
    let kid = key_id_string(&k).unwrap();
    assert_eq!(engine.lookup_probe(&k) & 8, 0);
    let now = mono_now_ms();
    inner
        .presence
        .write()
        .unwrap()
        .set_tentative_kids([(kid.as_str(), 5000)], now);
    let flags = engine.lookup_probe(&k);
    assert_ne!(flags & 8, 0);
    assert_eq!(flags & 1, 0);
    assert_eq!(inner.stats_map().get("presence_tentative_len"), Some(&1.0));
    // Published/add key takes priority over stale tentative.
    inner.presence.write().unwrap().apply_add(&kid, 1);
    let flags = engine.lookup_probe(&k);
    assert_eq!(flags & 8, 0);
    assert_eq!(flags & 1, 1);

    // Delta apply: adds/removes plus tentative replacement; an old kvcat
    // delta without tentative clears prior hints.
    let mut p = Presence::new();
    let k2 = offload_key(14);
    let kid2 = key_id_string(&k2).unwrap();
    let meta = ObjMeta {
        key: kid.clone(),
        len: 1,
        pos: 0,
        parent: "-".into(),
        class: "auto".into(),
        xxh3: String::new(),
        durability: String::new(),
        seg: String::new(),
        seg_off: 0,
        mac: String::new(),
    };
    let d = Delta {
        seq: 2,
        adds: vec![meta],
        removes: vec!["gone".into()],
        tentative: vec![TentativeKey {
            key: kid2.clone(),
            ttl_ms: 5000,
            ..Default::default()
        }],
        ..Default::default()
    };
    apply_delta_to_presence(&mut p, &d, 100);
    assert!(p.maybe_present(&kid, 100));
    assert!(!p.maybe_present("gone", 100));
    assert!(p.is_tentative(&kid2, 100));
    assert_eq!(p.tentative_count(), 1);
    let old = Delta {
        seq: 3,
        adds: vec![],
        removes: vec![],
        tentative: vec![],
        ..Default::default()
    };
    apply_delta_to_presence(&mut p, &old, 200);
    assert_eq!(p.tentative_count(), 0);
}

#[tokio::test]
async fn get_success_clears_cooldown_and_cooldown_fast_fails() {
    let body = vec![7u8; 8];
    let xxh_hex = kvs3_common::xxh3::xxh3_hex(&body);
    let engine = make_engine();
    let inner = engine.inner.clone();
    let k = offload_key(11);
    let kid = key_id_string(&k).unwrap();
    let ns_id = inner.current_ns_id();
    let inner_srv = inner.clone();
    let kid_srv = kid.clone();
    let ns_srv = ns_id.clone();
    let body_srv = body.clone();
    let req_count = Arc::new(AtomicUsize::new(0));
    let req_count2 = req_count.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            let inner_srv = inner_srv.clone();
            let kid_srv = kid_srv.clone();
            let ns_srv = ns_srv.clone();
            let body_srv = body_srv.clone();
            let xxh_hex = xxh_hex.clone();
            let req_count = req_count2.clone();
            tokio::spawn(async move {
                let bytes = read_http_request(&mut s).await;
                let text = String::from_utf8_lossy(&bytes);
                if !text.starts_with("GET ") {
                    return;
                }
                req_count.fetch_add(1, Ordering::SeqCst);
                // Inject a cooldown while the request is in flight so the
                // success path must observe it under a read lock and clear it.
                inner_srv.presence.write().unwrap().mark_cooldown(
                    &kid_srv,
                    mono_now_ms(),
                    KEY_COOLDOWN_DEFAULT_MS,
                    "parent",
                );
                let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nx-amz-meta-kv-ns: {}\r\nx-amz-meta-kv-key: {}\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {}\r\nConnection: close\r\n\r\n",
                        body_srv.len(),
                        ns_srv,
                        kid_srv,
                        xxh_hex
                    );
                let _ = s.write_all(head.as_bytes()).await;
                let _ = s.write_all(&body_srv).await;
            });
        }
    });
    inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
        vec![format!("http://{addr}")],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    )));
    inner.ready.store(true, Ordering::SeqCst);
    let mut buf = vec![0u8; 32];
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 4, 8) });
    *inner.slot_region.write().unwrap() = Some(region);
    let job = make_get_job(&inner, vec![k.clone()]);
    let comp = get::run_get_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(comp.bytes, 8);
    assert_eq!(inner.presence.read().unwrap().cooldown_count(), 0);
    assert_eq!(inner.metrics.zero_copy_objects.load(Ordering::Relaxed), 1);
    // Success path settles inflight bytes and records window bytes once.
    {
        let b = inner.budget.lock().unwrap();
        assert_eq!(b.inflight_read_bytes, 0);
        assert_eq!(b.window_bytes(), 8.0);
    }
    // Access report stores the compact raw key and converts to kid at 1 Hz.
    {
        let c = inner.control.lock().unwrap();
        assert_eq!(c.report_buf.access.len(), 1);
        assert_eq!(access_report_kids(&c.report_buf.access), vec![kid.clone()]);
    }

    // A pre-existing cooldown fast-fails without any S3 request.
    inner.presence.write().unwrap().mark_cooldown(
        &kid,
        mono_now_ms(),
        KEY_COOLDOWN_DEFAULT_MS,
        "parent",
    );
    let job2 = make_get_job(&inner, vec![k]);
    let comp2 = get::run_get_job(inner.clone(), job2).await;
    assert_eq!(comp2.failures, vec![FAIL_LOCAL]);
    assert!(inner.presence.read().unwrap().has_cooldown(&kid));
    assert_eq!(req_count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn get_budget_waiters_wake_without_lost_wakeups() {
    let mut cfg = base_cfg();
    cfg["io"]["max_inflight_reads"] = json!(12);
    // Small link rate makes q_max = max(b_share, row_bytes * K_WAY) = 64,
    // so only 8 of the 12 concurrent 8-byte reads fit the budget.
    cfg["io"]["link_bytes_per_s"] = json!(10);
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let _ = read_http_request(&mut s).await;
                tokio::time::sleep(Duration::from_millis(60)).await;
                let body = b"<Error><Code>NoSuchKey</Code></Error>";
                let head = format!(
                    "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(head.as_bytes()).await;
                let _ = s.write_all(body).await;
            });
        }
    });
    inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
        vec![format!("http://{addr}")],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    )));
    let mut buf = vec![0u8; 12 * 8];
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 12, 8) });
    *inner.slot_region.write().unwrap() = Some(region);
    let keys: Vec<Vec<u8>> = (0..12).map(|i| offload_key((i + 1) as u8)).collect();
    let mut job = make_get_job(&inner, keys);
    job.deadline = Instant::now() + Duration::from_secs(3);
    let comp = tokio::time::timeout(Duration::from_secs(4), get::run_get_job(inner.clone(), job))
        .await
        .expect("budget waiters deadlocked");
    assert!(comp.failures.iter().all(|f| *f == FAIL_NOT_FOUND));
    {
        let b = inner.budget.lock().unwrap();
        assert_eq!(b.inflight_read_bytes, 0);
        assert_eq!(b.window_bytes(), 0.0);
    }
    assert_eq!(comp.bytes, 0);
    assert!(inner.control.lock().unwrap().report_buf.access.is_empty());
}

#[tokio::test]
async fn run_put_job_multi_key_uploads_concurrently_in_order() {
    let (kv_url, _kvseen) = spawn_http_server(|req| {
        if req.path.contains("/claim") {
            (
                200,
                br#"{"results":["granted","granted","granted"]}"#.to_vec(),
            )
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let cur = Arc::new(AtomicUsize::new(0));
    let maxc = Arc::new(AtomicUsize::new(0));
    let cur2 = cur.clone();
    let maxc2 = maxc.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            let cur = cur2.clone();
            let maxc = maxc2.clone();
            tokio::spawn(async move {
                let bytes = read_http_request(&mut s).await;
                let text = String::from_utf8_lossy(&bytes);
                if text.starts_with("PUT ") {
                    let c = cur.fetch_add(1, Ordering::SeqCst) + 1;
                    maxc.fetch_max(c, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    cur.fetch_sub(1, Ordering::SeqCst);
                    let _ = s
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                } else {
                    let _ = s
                            .write_all(
                                b"HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                            )
                            .await;
                }
            });
        }
    });
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    {
        let mut c = inner.control.lock().unwrap();
        c.kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
        c.s3 = Some(Arc::new(S3Store::new(
            vec![format!("http://{addr}")],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
    }
    let keys = vec![offload_key(1), offload_key(2), offload_key(3)];
    let kids: Vec<String> = keys.iter().map(|k| key_id_string(k).unwrap()).collect();
    let mut buf = vec![0u8; 3 * 8];
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 3, 8) });
    *inner.slot_region.write().unwrap() = Some(region);
    let job = make_put_job(&inner, keys);
    let t0 = Instant::now();
    let comp = tokio::time::timeout(Duration::from_secs(3), put::run_put_job(inner.clone(), job))
        .await
        .unwrap();
    let elapsed = t0.elapsed();
    assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK, FAIL_OK]);
    assert!(comp.ok.iter().all(|b| *b));
    assert_eq!(comp.bytes, 24);
    assert_eq!(comp.release_token, 0);
    // 3 keys with window 2 and 150ms server delay overlap; sequential would
    // take 450ms and max concurrency would be 1.
    assert!(
        maxc.load(Ordering::SeqCst) >= 2,
        "expected concurrent PUTs, max={}",
        maxc.load(Ordering::SeqCst)
    );
    assert!(elapsed < Duration::from_millis(420), "{elapsed:?}");
    let ctrl = inner.control.lock().unwrap();
    let published_keys: Vec<String> = ctrl
        .pending_publishes
        .iter()
        .map(|(_, o)| o.key.clone())
        .collect();
    assert_eq!(published_keys, kids);
    assert!(ctrl.pending_releases.is_empty());
    drop(ctrl);
    assert_eq!(inner.presence.read().unwrap().own_write_count(), 3);
    // CompletionData is returned to the dispatcher (sole pusher), not queued.
    assert!(engine.poll().is_empty());
}

#[tokio::test]
async fn run_put_job_partial_failure_cancel_publishes_and_releases() {
    let (kv_url, _kvseen) = spawn_http_server(|req| {
        if req.path.contains("/claim") {
            (
                200,
                br#"{"results":["granted","granted","granted"]}"#.to_vec(),
            )
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let keys = vec![offload_key(1), offload_key(2), offload_key(3)];
    let kids: Vec<String> = keys.iter().map(|k| key_id_string(k).unwrap()).collect();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let kids_srv = kids.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            let kids = kids_srv.clone();
            tokio::spawn(async move {
                let bytes = read_http_request(&mut s).await;
                let text = String::from_utf8_lossy(&bytes);
                let first = text.lines().next().unwrap_or("");
                let path = first.split(' ').nth(1).unwrap_or("");
                if path.contains(&kids[0]) {
                    let _ = s
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                } else if path.contains(&kids[1]) {
                    let _ = s
                            .write_all(
                                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                            )
                            .await;
                } else {
                    // Exceed the job deadline so this key is cancelled.
                    tokio::time::sleep(Duration::from_millis(600)).await;
                    let _ = s
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                }
            });
        }
    });
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    {
        let mut c = inner.control.lock().unwrap();
        c.kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
        c.s3 = Some(Arc::new(S3Store::new(
            vec![format!("http://{addr}")],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
    }
    let mut buf = vec![0u8; 3 * 8];
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 3, 8) });
    *inner.slot_region.write().unwrap() = Some(region);
    let mut job = make_put_job(&inner, keys);
    job.deadline = Instant::now() + Duration::from_millis(200);
    let comp = tokio::time::timeout(Duration::from_secs(3), put::run_put_job(inner.clone(), job))
        .await
        .unwrap();
    assert_eq!(comp.failures, vec![FAIL_OK, FAIL_CONFIG, FAIL_CANCELLED]);
    assert_eq!(comp.ok, vec![true, false, false]);
    assert_eq!(comp.bytes, 8);
    {
        let ctrl = inner.control.lock().unwrap();
        assert_eq!(ctrl.pending_publishes.len(), 1);
        assert_eq!(ctrl.pending_publishes.obj(0).unwrap().key, kids[0]);
        let rel: Vec<String> = ctrl
            .pending_releases
            .iter()
            .map(|(_, k)| k.clone())
            .collect();
        assert_eq!(rel, vec![kids[1].clone(), kids[2].clone()]);
    }
    assert_eq!(inner.presence.read().unwrap().own_write_count(), 1);
    assert!(inner.metrics.config_error_count() >= 1);
    let now_s = mono_now_ms() as f64 / 1000.0;
    // DP-02: config errors and cancellations are not breaker samples.
    assert_eq!(
        inner.write_breaker.lock().unwrap().window_counts(now_s).1,
        0
    );
    assert!(inner.metrics.write_rows_error.load(Ordering::Relaxed) >= 1);
    assert!(inner.metrics.write_rows_cancelled.load(Ordering::Relaxed) >= 1);
}

#[derive(Clone)]
struct FullReq {
    method: String,
    path: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

struct FullResp {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    delay: Option<Duration>,
}

impl FullResp {
    fn new(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
            delay: None,
        }
    }
    fn header(mut self, k: &str, v: impl Into<String>) -> Self {
        self.headers.push((k.to_string(), v.into()));
        self
    }
    fn body(mut self, b: Vec<u8>) -> Self {
        self.body = b;
        self
    }
    fn delay(mut self, d: Duration) -> Self {
        self.delay = Some(d);
        self
    }
}

async fn read_http_request_full(s: &mut TcpStream) -> FullReq {
    let bytes = read_http_request(s).await;
    let head_end = bytes
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| p + 4)
        .unwrap_or(bytes.len());
    let text = String::from_utf8_lossy(&bytes[..head_end.min(bytes.len())]);
    let mut lines = text.lines();
    let first = lines.next().unwrap_or("");
    let mut parts = first.split(' ');
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    FullReq {
        method,
        path,
        headers,
        body: bytes[head_end.min(bytes.len())..].to_vec(),
    }
}

async fn spawn_full_http_server<F>(handler: F) -> (String, Arc<Mutex<Vec<FullReq>>>)
where
    F: Fn(&FullReq) -> FullResp + Send + Sync + 'static,
{
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    let handler = Arc::new(handler);
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            let handler = handler.clone();
            let seen = seen2.clone();
            tokio::spawn(async move {
                let rec = read_http_request_full(&mut s).await;
                seen.lock().unwrap().push(rec.clone());
                let resp = handler(&rec);
                if let Some(d) = resp.delay {
                    tokio::time::sleep(d).await;
                }
                let reason = match resp.status {
                    200 => "OK",
                    206 => "Partial Content",
                    404 => "Not Found",
                    409 => "Conflict",
                    500 => "Internal Server Error",
                    501 => "Not Implemented",
                    _ => "Status",
                };
                let mut head = format!("HTTP/1.1 {} {}\r\n", resp.status, reason);
                let mut has_cl = false;
                for (k, v) in &resp.headers {
                    if k.eq_ignore_ascii_case("content-length") {
                        has_cl = true;
                    }
                    head.push_str(&format!("{k}: {v}\r\n"));
                }
                if !has_cl {
                    head.push_str(&format!("Content-Length: {}\r\n", resp.body.len()));
                }
                head.push_str("Connection: close\r\n\r\n");
                let _ = s.write_all(head.as_bytes()).await;
                let _ = s.write_all(&resp.body).await;
            });
        }
    });
    (format!("http://{addr}"), seen)
}

fn parse_rdma_buffer(buffer: &str) -> (usize, usize) {
    let parts: Vec<&str> = buffer.split(':').collect();
    assert_eq!(parts.len(), 4, "buffer header {buffer}");
    assert_eq!(parts[0], "dram");
    let addr = match parts[2].strip_prefix("0x") {
        Some(hex) => usize::from_str_radix(hex, 16).unwrap(),
        None => parts[2].parse::<usize>().unwrap(),
    };
    let len = parts[3].parse::<usize>().unwrap();
    (addr, len)
}

fn cfg_with_rdma(timeout_ms: u64, margin_ms: u64) -> Value {
    let mut cfg = base_cfg();
    cfg["rdma"] = json!({
        "enabled": true,
        "transfer_timeout_ms": timeout_ms,
        "release_margin_ms": margin_ms
    });
    cfg
}

fn setup_get_engine(
    cfg: Value,
    endpoint: String,
    rows: usize,
    buf: &mut Vec<u8>,
) -> (Engine, Arc<EngineInner>) {
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
        vec![endpoint],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    )));
    *buf = vec![0u8; rows * 8];
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), rows, 8) });
    *inner.slot_region.write().unwrap() = Some(region);
    inner.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::new()));
    (engine, inner)
}

#[derive(Clone, Copy)]
enum MockPart {
    RdmaOk,
    NoReply,
    Reply501,
    Mismatch,
    NoEtag,
    Status(u16),
    Delay(Duration),
}

#[derive(Clone, Copy)]
enum MockComplete {
    Ok,
    Status(u16),
    Delay(Duration),
}

async fn spawn_mpu_s3(
    create_status: u16,
    part: MockPart,
    complete: MockComplete,
) -> (String, Arc<Mutex<Vec<FullReq>>>, Arc<Mutex<Vec<Vec<u8>>>>) {
    let parts = Arc::new(Mutex::new(Vec::new()));
    let parts2 = parts.clone();
    let (url, seen) = spawn_full_http_server(move |req| {
            let query = req
                .path
                .split_once('?')
                .map(|(_, q)| q)
                .unwrap_or("");
            if req.method == "POST" && query == "uploads=" {
                if create_status != 200 {
                    return FullResp::new(create_status);
                }
                return FullResp::new(200).body(
                    b"<InitiateMultipartUploadResult><UploadId>up-1</UploadId></InitiateMultipartUploadResult>"
                        .to_vec(),
                );
            }
            if req.method == "PUT" && query.contains("partNumber=1") {
                let buf_h = match req.headers.get("x-rustfs-nixl-buffer") {
                    Some(h) => h.clone(),
                    None => return FullResp::new(200),
                };
                let (addr, len) = parse_rdma_buffer(&buf_h);
                let data =
                    unsafe { std::slice::from_raw_parts(addr as *const u8, len).to_vec() };
                parts2.lock().unwrap().push(data);
                return match part {
                    MockPart::RdmaOk => FullResp::new(200)
                        .header("etag", "\"etag-1\"")
                        .header("x-amz-rdma-reply", "200")
                        .header("x-amz-rdma-bytes-transferred", len.to_string()),
                    MockPart::NoReply => FullResp::new(200)
                        .header("etag", "\"etag-1\"")
                        .header("x-amz-rdma-bytes-transferred", len.to_string()),
                    MockPart::Reply501 => FullResp::new(200)
                        .header("etag", "\"etag-1\"")
                        .header("x-amz-rdma-reply", "501")
                        .header("x-amz-rdma-bytes-transferred", len.to_string()),
                    MockPart::Mismatch => FullResp::new(200)
                        .header("etag", "\"etag-1\"")
                        .header("x-amz-rdma-reply", "200")
                        .header("x-amz-rdma-bytes-transferred", (len - 1).to_string()),
                    MockPart::NoEtag => FullResp::new(200)
                        .header("x-amz-rdma-reply", "200")
                        .header("x-amz-rdma-bytes-transferred", len.to_string()),
                    MockPart::Status(s) => FullResp::new(s),
                    MockPart::Delay(d) => FullResp::new(200)
                        .header("etag", "\"etag-1\"")
                        .header("x-amz-rdma-reply", "200")
                        .header("x-amz-rdma-bytes-transferred", len.to_string())
                        .delay(d),
                };
            }
            if req.method == "POST" && query.starts_with("uploadId=") {
                return match complete {
                    MockComplete::Ok => {
                        FullResp::new(200).body(b"<CompleteMultipartUploadResult/>".to_vec())
                    }
                    MockComplete::Status(s) => FullResp::new(s),
                    MockComplete::Delay(d) => FullResp::new(200).delay(d),
                };
            }
            if req.method == "DELETE" && query.starts_with("uploadId=") {
                return FullResp::new(200);
            }
            if req.method == "PUT" && query.is_empty() {
                return FullResp::new(200);
            }
            FullResp::new(404)
        })
        .await;
    (url, seen, parts)
}

fn setup_put_engine(
    cfg: Value,
    endpoint: String,
    rows: usize,
    buf: &mut Vec<u8>,
    transport: Option<Arc<dyn crate::rdma::RdmaTransport>>,
) -> (Engine, Arc<EngineInner>) {
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
        vec![endpoint],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    )));
    *buf = vec![0u8; rows * 8];
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), rows, 8) });
    *inner.slot_region.write().unwrap() = Some(region);
    if let Some(t) = transport {
        inner.set_rdma_transport(t);
    }
    (engine, inner)
}

async fn attach_granted_kvcat(inner: &Arc<EngineInner>, n_grants: usize) {
    let results = vec!["\"granted\""; n_grants].join(",");
    let body = format!("{{\"results\":[{results}]}}").into_bytes();
    let (kv_url, _seen) = spawn_http_server(move |req| {
        if req.path.contains("/claim") {
            (200, body.clone())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    inner.control.lock().unwrap().kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
}

fn put_pattern() -> Vec<u8> {
    (0..8).map(|i| 0xA0u8 + i as u8).collect()
}

#[tokio::test]
async fn rdma_put_multipart_happy_path_stages_part_and_publishes() {
    let pattern = put_pattern();
    let (url, seen, parts) = spawn_mpu_s3(200, MockPart::RdmaOk, MockComplete::Ok).await;
    let mut buf = Vec::new();
    let (_engine, inner) = setup_put_engine(
        cfg_with_rdma(1000, 100),
        url,
        1,
        &mut buf,
        Some(Arc::new(crate::rdma::SimulatedRdmaTransport::new())),
    );
    buf.copy_from_slice(&pattern);
    attach_granted_kvcat(&inner, 1).await;
    let keys = vec![offload_key(1)];
    let kid = key_id_string(&keys[0]).unwrap();
    let job = make_put_job(&inner, keys);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(comp.ok, vec![true]);
    assert_eq!(comp.bytes, 8);
    assert_eq!(comp.release_token, 0);
    assert_eq!(parts.lock().unwrap().len(), 1);
    assert_eq!(parts.lock().unwrap()[0], pattern);
    assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.rdma_put_bytes.load(Ordering::Relaxed), 8);
    assert_eq!(inner.metrics.rdma_put_fallbacks.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.rdma_put_declines.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.rdma_put_uncertain.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 8);
    let stats = inner.stats_map();
    assert_eq!(stats.get("rdma_put_objects"), Some(&1.0));
    assert_eq!(stats.get("rdma_put_bytes"), Some(&8.0));
    assert_eq!(stats.get("rdma_mode"), Some(&2.0));
    {
        let ctrl = inner.control.lock().unwrap();
        assert_eq!(ctrl.pending_publishes.len(), 1);
        assert_eq!(ctrl.pending_publishes.obj(0).unwrap().key, kid);
        assert!(ctrl.pending_releases.is_empty());
    }
    let ns_id = inner.current_ns_id();
    let recs = seen.lock().unwrap();
    assert_eq!(recs.len(), 3);
    // CreateMultipartUpload: signed metadata and empty body.
    assert_eq!(recs[0].method, "POST");
    assert!(recs[0].path.starts_with("/kv-test-bucket/"));
    assert!(recs[0].path.contains("?uploads="));
    assert!(recs[0].body.is_empty());
    assert_eq!(
        recs[0].headers.get("x-amz-meta-kv-ns").map(String::as_str),
        Some(ns_id.as_str())
    );
    // UploadPart via RDMA: empty body, three signed NIXL headers.
    assert_eq!(recs[1].method, "PUT");
    assert!(recs[1].path.contains("partNumber=1"));
    assert!(recs[1].path.contains("uploadId=up-1"));
    assert!(recs[1].body.is_empty());
    assert_eq!(
        recs[1].headers.get("content-length").map(String::as_str),
        Some("0")
    );
    assert_eq!(
        recs[1]
            .headers
            .get("x-rustfs-nixl-agent")
            .map(String::as_str),
        Some("sim")
    );
    assert_eq!(
        recs[1]
            .headers
            .get("x-rustfs-nixl-metadata")
            .map(String::as_str),
        Some("c2ltLW1k")
    );
    assert!(recs[1]
        .headers
        .get("x-rustfs-nixl-buffer")
        .unwrap()
        .starts_with("dram:0:0x"));
    let (p1, q1) = recs[1].path.split_once('?').unwrap();
    let verified = kvs3_common::s3::sigv4::verify_request(
        "PUT",
        p1,
        q1,
        &recs[1].headers,
        &recs[1].body,
        &s3_creds(),
        "us-east-1",
        kvs3_common::s3::sigv4::epoch_now(),
        300,
    );
    assert!(verified.is_ok(), "upload part signature: {verified:?}");
    let parsed = verified.unwrap();
    for h in [
        "x-rustfs-nixl-agent",
        "x-rustfs-nixl-metadata",
        "x-rustfs-nixl-buffer",
    ] {
        assert!(parsed.signed_headers.iter().any(|s| s == h), "{h}");
    }
    // CompleteMultipartUpload with ETag XML.
    assert_eq!(recs[2].method, "POST");
    assert!(recs[2].path.contains("uploadId=up-1"));
    assert!(recs[2].headers.get("content-type").map(String::as_str) == Some("application/xml"));
    let xml = String::from_utf8_lossy(&recs[2].body).to_string();
    assert!(xml.contains("<PartNumber>1</PartNumber>"));
    assert!(xml.contains("etag-1"));
    assert!(!recs.iter().any(|r| r.method == "DELETE"));
}

#[tokio::test]
async fn rdma_put_declined_aborts_and_falls_back_to_http() {
    for part in [
        MockPart::NoReply,
        MockPart::Reply501,
        MockPart::Mismatch,
        MockPart::NoEtag,
    ] {
        let pattern = put_pattern();
        let (url, seen, _parts) = spawn_mpu_s3(200, part, MockComplete::Ok).await;
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(
            cfg_with_rdma(1000, 100),
            url,
            1,
            &mut buf,
            Some(Arc::new(crate::rdma::SimulatedRdmaTransport::new())),
        );
        buf.copy_from_slice(&pattern);
        attach_granted_kvcat(&inner, 1).await;
        let keys = vec![offload_key(2)];
        let kid = key_id_string(&keys[0]).unwrap();
        let job = make_put_job(&inner, keys);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(comp.ok, vec![true]);
        assert_eq!(comp.bytes, 8);
        assert_eq!(comp.release_token, 0);
        assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.rdma_put_declines.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.rdma_put_fallbacks.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.rdma_put_uncertain.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 8);
        // RDMA UploadPart attempt + plain HTTP fallback attempt both count.
        assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 2);
        assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 16);
        assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.put_durable_objects.load(Ordering::Relaxed), 1);
        assert_eq!(inner.stats_map().get("put_physical_wa"), Some(&2.0));
        {
            let ctrl = inner.control.lock().unwrap();
            assert_eq!(ctrl.pending_publishes.len(), 1);
            assert_eq!(ctrl.pending_publishes.obj(0).unwrap().key, kid);
        }
        let recs = seen.lock().unwrap();
        assert_eq!(recs.len(), 4);
        assert_eq!(recs[0].method, "POST");
        assert_eq!(recs[1].method, "PUT");
        assert!(recs[1].path.contains("partNumber=1"));
        assert!(recs[1].body.is_empty());
        assert_eq!(recs[2].method, "DELETE");
        assert!(recs[2].path.contains("uploadId=up-1"));
        assert_eq!(recs[3].method, "PUT");
        assert!(!recs[3].path.contains('?'));
        assert_eq!(recs[3].body, pattern);
        assert!(!recs[3].headers.contains_key("x-rustfs-nixl-buffer"));
        assert!(!recs
            .iter()
            .any(|r| r.method == "POST" && r.path.contains("uploadId=")));
    }
}

#[tokio::test]
async fn rdma_put_complete_uncertain_does_not_fallback() {
    for (complete, put_timeout) in [
        (MockComplete::Status(500), 1000u64),
        (MockComplete::Delay(Duration::from_millis(300)), 100u64),
    ] {
        let pattern = put_pattern();
        let (url, seen, _parts) = spawn_mpu_s3(200, MockPart::RdmaOk, complete).await;
        let mut cfg = cfg_with_rdma(50, 10);
        cfg["io"]["put_timeout_ms"] = json!(put_timeout.max(100));
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(
            cfg,
            url,
            1,
            &mut buf,
            Some(Arc::new(crate::rdma::SimulatedRdmaTransport::new())),
        );
        buf.copy_from_slice(&pattern);
        attach_granted_kvcat(&inner, 1).await;
        let keys = vec![offload_key(3)];
        let job = make_put_job(&inner, keys);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_TRANSIENT]);
        assert_eq!(comp.ok, vec![false]);
        assert_eq!(comp.bytes, 0);
        assert_eq!(comp.release_token, 0);
        assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.rdma_put_fallbacks.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.rdma_put_uncertain.load(Ordering::Relaxed), 1);
        assert!(inner.control.lock().unwrap().pending_publishes.is_empty());
        let recs = seen.lock().unwrap();
        assert!(recs
            .iter()
            .any(|r| r.method == "DELETE" && r.path.contains("uploadId=up-1")));
        assert!(!recs
            .iter()
            .any(|r| r.method == "PUT" && !r.path.contains('?')));
    }
}

#[tokio::test]
async fn rdma_put_complete_4xx_aborts_and_falls_back_to_http() {
    let pattern = put_pattern();
    let (url, seen, _parts) = spawn_mpu_s3(200, MockPart::RdmaOk, MockComplete::Status(404)).await;
    let mut buf = Vec::new();
    let (_engine, inner) = setup_put_engine(
        cfg_with_rdma(1000, 100),
        url,
        1,
        &mut buf,
        Some(Arc::new(crate::rdma::SimulatedRdmaTransport::new())),
    );
    buf.copy_from_slice(&pattern);
    attach_granted_kvcat(&inner, 1).await;
    let keys = vec![offload_key(4)];
    let job = make_put_job(&inner, keys);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(comp.bytes, 8);
    assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.rdma_put_fallbacks.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.rdma_put_uncertain.load(Ordering::Relaxed), 0);
    let recs = seen.lock().unwrap();
    let delete_pos = recs.iter().position(|r| r.method == "DELETE").unwrap();
    let fallback_pos = recs
        .iter()
        .position(|r| r.method == "PUT" && !r.path.contains('?'))
        .unwrap();
    assert!(delete_pos < fallback_pos);
    assert_eq!(recs[fallback_pos].body, pattern);
}

#[tokio::test]
async fn rdma_put_uncertain_waits_then_aborts_and_falls_back() {
    for (part, put_timeout) in [
        (MockPart::Status(500), 1000u64),
        (MockPart::Delay(Duration::from_millis(300)), 100u64),
    ] {
        let pattern = put_pattern();
        let (url, seen, _parts) = spawn_mpu_s3(200, part, MockComplete::Ok).await;
        let mut cfg = cfg_with_rdma(50, 10);
        cfg["io"]["put_timeout_ms"] = json!(put_timeout.max(100));
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(
            cfg,
            url,
            1,
            &mut buf,
            Some(Arc::new(crate::rdma::SimulatedRdmaTransport::new())),
        );
        buf.copy_from_slice(&pattern);
        attach_granted_kvcat(&inner, 1).await;
        let keys = vec![offload_key(5)];
        let job = make_put_job(&inner, keys);
        let t0 = Instant::now();
        let comp = put::run_put_job(inner.clone(), job).await;
        let elapsed = t0.elapsed();
        assert!(
            elapsed >= Duration::from_millis(60),
            "uncertain wait not honored: {elapsed:?}"
        );
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(comp.ok, vec![true]);
        assert_eq!(comp.bytes, 8);
        assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.rdma_put_uncertain.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.rdma_put_fallbacks.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.rdma_put_declines.load(Ordering::Relaxed), 0);
        let recs = seen.lock().unwrap();
        let delete_pos = recs.iter().position(|r| r.method == "DELETE").unwrap();
        let fallback_pos = recs
            .iter()
            .position(|r| r.method == "PUT" && !r.path.contains('?'))
            .unwrap();
        assert!(delete_pos < fallback_pos);
        assert_eq!(recs[fallback_pos].body, pattern);
    }
}

#[tokio::test]
async fn rdma_put_create_failure_falls_back_without_upload_part() {
    let pattern = put_pattern();
    let (url, seen, _parts) = spawn_mpu_s3(404, MockPart::RdmaOk, MockComplete::Ok).await;
    let mut buf = Vec::new();
    let (_engine, inner) = setup_put_engine(
        cfg_with_rdma(1000, 100),
        url,
        1,
        &mut buf,
        Some(Arc::new(crate::rdma::SimulatedRdmaTransport::new())),
    );
    buf.copy_from_slice(&pattern);
    attach_granted_kvcat(&inner, 1).await;
    let keys = vec![offload_key(6)];
    let job = make_put_job(&inner, keys);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(comp.bytes, 8);
    assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.rdma_put_fallbacks.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.rdma_put_declines.load(Ordering::Relaxed), 0);
    let recs = seen.lock().unwrap();
    assert_eq!(recs.len(), 2);
    assert_eq!(recs[0].method, "POST");
    assert!(recs[0].path.contains("uploads="));
    assert_eq!(recs[1].method, "PUT");
    assert!(!recs[1].path.contains('?'));
    assert_eq!(recs[1].body, pattern);
    assert!(!recs.iter().any(|r| r.path.contains("partNumber=")));
    assert!(!recs.iter().any(|r| r.method == "DELETE"));
}

#[tokio::test]
async fn rdma_put_header_failure_falls_back_to_http() {
    let pattern = put_pattern();
    let (url, seen, _parts) = spawn_mpu_s3(200, MockPart::RdmaOk, MockComplete::Ok).await;
    let mut buf = Vec::new();
    let (_engine, inner) = setup_put_engine(
        cfg_with_rdma(1000, 100),
        url,
        1,
        &mut buf,
        Some(Arc::new(crate::rdma::SimulatedRdmaTransport::failing())),
    );
    buf.copy_from_slice(&pattern);
    attach_granted_kvcat(&inner, 1).await;
    let keys = vec![offload_key(7)];
    let job = make_put_job(&inner, keys);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.rdma_put_fallbacks.load(Ordering::Relaxed), 1);
    let recs = seen.lock().unwrap();
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0].method, "PUT");
    assert_eq!(recs[0].body, pattern);
    assert!(!recs[0].headers.contains_key("x-rustfs-nixl-buffer"));
}

#[tokio::test]
async fn transport_mode_http_and_get_put_use_http_only() {
    let cases: Vec<(Value, u64, bool)> = vec![
        (json!({"mode": "http"}), 0, false),
        (json!({"mode": "http", "enabled": true}), 0, false),
        (json!({"mode": "get"}), 1, true),
        (json!({"enabled": true, "put_enabled": false}), 1, true),
        (json!({"enabled": false}), 0, false),
    ];
    for (rdma, mode_code, get_transport) in cases {
        let pattern = put_pattern();
        let (url, seen, _parts) = spawn_mpu_s3(200, MockPart::RdmaOk, MockComplete::Ok).await;
        let mut cfg = base_cfg();
        cfg["rdma"] = rdma.clone();
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(
            cfg,
            url,
            1,
            &mut buf,
            Some(Arc::new(crate::rdma::SimulatedRdmaTransport::new())),
        );
        buf.copy_from_slice(&pattern);
        attach_granted_kvcat(&inner, 1).await;
        assert!(!inner.rdma_put_enabled(), "rdma={rdma}");
        assert_eq!(
            inner.get_rdma_transport().is_some(),
            get_transport,
            "rdma={rdma}"
        );
        assert_eq!(
            inner.stats_map().get("rdma_mode"),
            Some(&(mode_code as f64))
        );
        if mode_code == 0 {
            assert!(crate::rdma::create_transport(&inner.cfg, 0x1000, 64).is_none());
        }
        let keys = vec![offload_key(8)];
        let job = make_put_job(&inner, keys);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(comp.bytes, 8);
        assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.rdma_put_fallbacks.load(Ordering::Relaxed), 0);
        let recs = seen.lock().unwrap();
        assert_eq!(recs.len(), 1, "rdma={rdma}");
        assert_eq!(recs[0].method, "PUT");
        assert!(!recs[0].path.contains('?'));
        assert_eq!(recs[0].body, pattern);
        assert!(!recs[0].headers.contains_key("x-rustfs-nixl-buffer"));
    }
}

#[tokio::test]
async fn transport_mode_http_and_get_gate_rdma_get_headers() {
    for (rdma, rdma_headers_expected) in [
        (json!({"mode": "http", "enabled": true}), false),
        (json!({"mode": "get"}), true),
    ] {
        let body: Vec<u8> = (0..8).map(|i| 0x70u8 + i as u8).collect();
        let mut cfg = base_cfg();
        cfg["rdma"] = rdma.clone();
        let engine = make_engine_v(cfg);
        let inner = engine.inner.clone();
        let k = offload_key(35);
        let kid = key_id_string(&k).unwrap();
        let ns_id = inner.current_ns_id();
        let body_srv = body.clone();
        let ns_srv = ns_id.clone();
        let kid_srv = kid.clone();
        let (url, seen) = spawn_full_http_server(move |req| {
            if req.headers.contains_key("x-rustfs-nixl-buffer") {
                let buf_h = req.headers.get("x-rustfs-nixl-buffer").unwrap();
                let (addr, len) = parse_rdma_buffer(buf_h);
                assert_eq!(len, body_srv.len());
                unsafe {
                    std::ptr::copy_nonoverlapping(body_srv.as_ptr(), addr as *mut u8, len);
                }
                let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
                FullResp::new(200)
                    .header("Content-Length", "0")
                    .header("x-amz-rdma-reply", "200")
                    .header("x-amz-rdma-bytes-transferred", body_srv.len().to_string())
                    .header("x-amz-meta-kv-ns", ns_srv.clone())
                    .header("x-amz-meta-kv-key", kid_srv.clone())
                    .header("x-amz-meta-kv-parent", "-")
                    .header("x-amz-meta-kv-xxh3", xxh)
            } else {
                let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
                FullResp::new(200)
                    .header("Content-Length", body_srv.len().to_string())
                    .header("x-amz-meta-kv-ns", ns_srv.clone())
                    .header("x-amz-meta-kv-key", kid_srv.clone())
                    .header("x-amz-meta-kv-parent", "-")
                    .header("x-amz-meta-kv-xxh3", xxh)
                    .body(body_srv.clone())
            }
        })
        .await;
        inner.ready.store(true, Ordering::SeqCst);
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![url],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        let mut buf = vec![0u8; 8];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        inner.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::new()));
        let job = make_get_job(&inner, vec![k]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK], "rdma={rdma}");
        assert_eq!(comp.release_token, 0);
        assert_eq!(&buf[..8], &body[..]);
        let recs = seen.lock().unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!(
            recs[0].headers.contains_key("x-rustfs-nixl-buffer"),
            rdma_headers_expected,
            "rdma={rdma}"
        );
        let expected_rdma_get = if rdma_headers_expected { 1 } else { 0 };
        assert_eq!(
            inner.metrics.rdma_get_objects.load(Ordering::Relaxed),
            expected_rdma_get
        );
        assert_eq!(inner.metrics.rdma_fallbacks.load(Ordering::Relaxed), 0);
    }
}

#[tokio::test]
async fn rdma_get_happy_path_writes_slot_and_signs_headers() {
    let body: Vec<u8> = (0..8).map(|i| 0xA0u8 + i as u8).collect();
    let engine = make_engine_v(cfg_with_rdma(1000, 100));
    let inner = engine.inner.clone();
    let k = offload_key(21);
    let kid = key_id_string(&k).unwrap();
    let ns_id = inner.current_ns_id();
    let body_srv = body.clone();
    let ns_srv = ns_id.clone();
    let kid_srv = kid.clone();
    let (url, seen) = spawn_full_http_server(move |req| {
        let buf_h = req
            .headers
            .get("x-rustfs-nixl-buffer")
            .expect("rdma buffer header");
        let (addr, len) = parse_rdma_buffer(buf_h);
        assert_eq!(len, body_srv.len());
        unsafe {
            std::ptr::copy_nonoverlapping(body_srv.as_ptr(), addr as *mut u8, len);
        }
        let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
        FullResp::new(200)
            .header("Content-Length", "0")
            .header("x-amz-rdma-reply", "200")
            .header("x-amz-rdma-bytes-transferred", body_srv.len().to_string())
            .header("x-amz-meta-kv-ns", ns_srv.clone())
            .header("x-amz-meta-kv-key", kid_srv.clone())
            .header("x-amz-meta-kv-parent", "-")
            .header("x-amz-meta-kv-xxh3", xxh)
    })
    .await;
    inner.ready.store(true, Ordering::SeqCst);
    inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
        vec![url],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    )));
    let mut buf = vec![0u8; 8];
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
    *inner.slot_region.write().unwrap() = Some(region);
    inner.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::new()));
    let job = make_get_job(&inner, vec![k]);
    let comp = get::run_get_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(comp.ok, vec![true]);
    assert_eq!(comp.bytes, 8);
    assert_eq!(comp.release_token, 0);
    assert_eq!(&buf[..8], &body[..]);
    assert_eq!(inner.metrics.rdma_get_objects.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.rdma_get_bytes.load(Ordering::Relaxed), 8);
    assert_eq!(inner.metrics.zero_copy_objects.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.rdma_fallbacks.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.rdma_declines.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.rdma_uncertain.load(Ordering::Relaxed), 0);
    assert!(engine.released_tokens().is_empty());
    let stats = inner.stats_map();
    assert_eq!(stats.get("rdma_get_objects"), Some(&1.0));
    assert_eq!(stats.get("rdma_get_bytes"), Some(&8.0));
    assert_eq!(stats.get("rdma_enabled"), Some(&1.0));
    let records = seen.lock().unwrap();
    assert_eq!(records.len(), 1);
    let rec = &records[0];
    assert_eq!(rec.method, "GET");
    assert_eq!(
        rec.headers.get("x-rustfs-nixl-agent").map(String::as_str),
        Some("sim")
    );
    assert_eq!(
        rec.headers
            .get("x-rustfs-nixl-metadata")
            .map(String::as_str),
        Some("c2ltLW1k")
    );
    assert!(rec
        .headers
        .get("x-rustfs-nixl-buffer")
        .unwrap()
        .starts_with("dram:0:0x"));
    let verified = kvs3_common::s3::sigv4::verify_request(
        "GET",
        &rec.path,
        "",
        &rec.headers,
        &rec.body,
        &s3_creds(),
        "us-east-1",
        kvs3_common::s3::sigv4::epoch_now(),
        300,
    );
    assert!(
        verified.is_ok(),
        "RDMA headers must be signed: {verified:?}"
    );
    let parsed = verified.unwrap();
    for h in [
        "x-rustfs-nixl-agent",
        "x-rustfs-nixl-metadata",
        "x-rustfs-nixl-buffer",
    ] {
        assert!(
            parsed.signed_headers.iter().any(|s| s == h),
            "header {h} missing from signed headers {:?}",
            parsed.signed_headers
        );
    }
}

#[tokio::test]
async fn rdma_get_validation_failures_are_corrupt_without_release_token() {
    let body: Vec<u8> = (0..8).map(|i| 0x30u8 + i as u8).collect();
    for case in 0..2 {
        let engine = make_engine_v(cfg_with_rdma(1000, 100));
        let inner = engine.inner.clone();
        let k = offload_key(22 + case as u8);
        let kid = key_id_string(&k).unwrap();
        let ns_id = inner.current_ns_id();
        let body_srv = body.clone();
        let ns_srv = ns_id.clone();
        let kid_srv = kid.clone();
        let (url, _seen) = spawn_full_http_server(move |req| {
            let buf_h = req.headers.get("x-rustfs-nixl-buffer").unwrap();
            let (addr, len) = parse_rdma_buffer(buf_h);
            let content = if case == 0 {
                vec![0xEEu8; len]
            } else {
                body_srv.clone()
            };
            unsafe {
                std::ptr::copy_nonoverlapping(content.as_ptr(), addr as *mut u8, len);
            }
            let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
            let bt = if case == 0 { "8" } else { "7" };
            FullResp::new(200)
                .header("Content-Length", "0")
                .header("x-amz-rdma-reply", "200")
                .header("x-amz-rdma-bytes-transferred", bt)
                .header("x-amz-meta-kv-ns", ns_srv.clone())
                .header("x-amz-meta-kv-key", kid_srv.clone())
                .header("x-amz-meta-kv-parent", "-")
                .header("x-amz-meta-kv-xxh3", xxh)
        })
        .await;
        inner.ready.store(true, Ordering::SeqCst);
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![url],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        let mut buf = vec![0u8; 8];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        inner.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::new()));
        let job = make_get_job(&inner, vec![k]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_CORRUPT], "case {case}");
        assert_eq!(comp.release_token, 0);
        assert_eq!(inner.metrics.rdma_uncertain.load(Ordering::Relaxed), 0);
        let (reason_expected, reason) = {
            let ctrl = inner.control.lock().unwrap();
            assert_eq!(ctrl.report_buf.corrupt.len(), 1, "case {case}");
            let reason = ctrl.report_buf.corrupt[0].reason.clone();
            drop(ctrl);
            assert!(inner
                .presence
                .read()
                .unwrap()
                .is_absent(&kid, mono_now_ms()));
            (if case == 0 { "xxh3" } else { "len" }, reason)
        };
        assert_eq!(reason, reason_expected, "case {case}");
    }
}

#[tokio::test]
async fn rdma_ignored_headers_fall_back_to_http_body() {
    let body: Vec<u8> = (0..8).map(|i| 0x40u8 + i as u8).collect();
    let engine = make_engine_v(cfg_with_rdma(1000, 100));
    let inner = engine.inner.clone();
    let k = offload_key(24);
    let kid = key_id_string(&k).unwrap();
    let ns_id = inner.current_ns_id();
    let body_srv = body.clone();
    let (url, seen) = spawn_full_http_server(move |_req| {
        let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
        FullResp::new(200)
            .header("Content-Length", "8")
            .header("x-amz-meta-kv-ns", ns_id.clone())
            .header("x-amz-meta-kv-key", kid.clone())
            .header("x-amz-meta-kv-parent", "-")
            .header("x-amz-meta-kv-xxh3", xxh)
            .body(body_srv.clone())
    })
    .await;
    inner.ready.store(true, Ordering::SeqCst);
    inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
        vec![url],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    )));
    let mut buf = vec![0u8; 8];
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
    *inner.slot_region.write().unwrap() = Some(region);
    inner.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::new()));
    let job = make_get_job(&inner, vec![k]);
    let comp = get::run_get_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(comp.release_token, 0);
    assert_eq!(&buf[..8], &body[..]);
    assert_eq!(inner.metrics.rdma_fallbacks.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.rdma_get_objects.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.zero_copy_objects.load(Ordering::Relaxed), 1);
    let records = seen.lock().unwrap();
    assert_eq!(records.len(), 1);
    assert!(records[0].headers.contains_key("x-rustfs-nixl-buffer"));
}

#[tokio::test]
async fn rdma_decline_retries_plain_http_and_succeeds() {
    let body: Vec<u8> = (0..8).map(|i| 0x50u8 + i as u8).collect();
    for decline_status in [501u16, 200u16] {
        let engine = make_engine_v(cfg_with_rdma(1000, 100));
        let inner = engine.inner.clone();
        let k = offload_key(25);
        let kid = key_id_string(&k).unwrap();
        let ns_id = inner.current_ns_id();
        let body_srv = body.clone();
        let ns_srv = ns_id.clone();
        let kid_srv = kid.clone();
        let (url, seen) = spawn_full_http_server(move |req| {
            if req.headers.contains_key("x-rustfs-nixl-buffer") {
                FullResp::new(decline_status)
                    .header("Content-Length", "0")
                    .header("x-amz-rdma-reply", "501")
            } else {
                let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
                FullResp::new(200)
                    .header("Content-Length", "8")
                    .header("x-amz-meta-kv-ns", ns_srv.clone())
                    .header("x-amz-meta-kv-key", kid_srv.clone())
                    .header("x-amz-meta-kv-parent", "-")
                    .header("x-amz-meta-kv-xxh3", xxh)
                    .body(body_srv.clone())
            }
        })
        .await;
        inner.ready.store(true, Ordering::SeqCst);
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![url],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        let mut buf = vec![0u8; 8];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        inner.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::new()));
        let job = make_get_job(&inner, vec![k]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK], "status {decline_status}");
        assert_eq!(comp.release_token, 0);
        assert_eq!(&buf[..8], &body[..]);
        assert_eq!(inner.metrics.rdma_declines.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.rdma_fallbacks.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.rdma_uncertain.load(Ordering::Relaxed), 0);
        {
            let ctrl = inner.control.lock().unwrap();
            assert!(ctrl.report_buf.corrupt.is_empty());
            assert!(ctrl.report_buf.absent.is_empty());
        }
        assert!(!inner
            .presence
            .read()
            .unwrap()
            .is_absent(&kid, mono_now_ms()));
        let records = seen.lock().unwrap();
        assert_eq!(records.len(), 2, "status {decline_status}");
        assert!(records[0].headers.contains_key("x-rustfs-nixl-buffer"));
        assert!(!records[1].headers.contains_key("x-rustfs-nixl-buffer"));
    }
}

#[tokio::test]
async fn rdma_uncertain_timeout_and_500_defer_release_tokens() {
    // Subcase 1: timeout after RDMA headers were sent.
    {
        let (url, _seen) = spawn_full_http_server(|_req| {
            FullResp::new(200)
                .header("Content-Length", "0")
                .header("x-amz-rdma-reply", "200")
                .delay(Duration::from_millis(500))
        })
        .await;
        let mut buf = Vec::new();
        let (engine, inner) = setup_get_engine(cfg_with_rdma(80, 40), url, 1, &mut buf);
        let k = offload_key(30);
        let job = make_get_job(&inner, vec![k]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_TRANSIENT]);
        assert_eq!(comp.ok, vec![false]);
        let token = comp.release_token;
        assert_ne!(token, 0);
        assert_eq!(inner.metrics.rdma_uncertain.load(Ordering::Relaxed), 1);
        assert!(engine.released_tokens().is_empty());
        assert_eq!(inner.stats_map().get("rdma_pending_releases"), Some(&1.0));
        inner.await_rdma_releases();
        assert_eq!(engine.released_tokens(), vec![token]);
        assert_eq!(inner.stats_map().get("rdma_pending_releases"), Some(&0.0));
    }
    // Subcase 2: HTTP 500 without an RDMA reply is uncertain.
    {
        let (url, _seen) =
            spawn_full_http_server(|_req| FullResp::new(500).header("Content-Length", "0")).await;
        let mut buf = Vec::new();
        let (engine, inner) = setup_get_engine(cfg_with_rdma(20, 0), url, 1, &mut buf);
        let k = offload_key(31);
        let job = make_get_job(&inner, vec![k]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_TRANSIENT]);
        let token = comp.release_token;
        assert_ne!(token, 0);
        assert_eq!(inner.metrics.rdma_uncertain.load(Ordering::Relaxed), 1);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(engine.released_tokens(), vec![token]);
    }
    // Subcase 3: connection error after RDMA headers were attached.
    {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let mut buf = Vec::new();
        let (engine, inner) =
            setup_get_engine(cfg_with_rdma(20, 0), format!("http://{addr}"), 1, &mut buf);
        let k = offload_key(32);
        let job = make_get_job(&inner, vec![k]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_TRANSIENT]);
        // Pre-send connect failure is certain: no deferred release token and
        // no uncertainty quarantine.
        let token = comp.release_token;
        assert_eq!(token, 0);
        assert_eq!(inner.metrics.rdma_uncertain.load(Ordering::Relaxed), 0);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(engine.released_tokens().is_empty());
    }
}

#[tokio::test]
async fn rdma_deferred_release_await_waits_and_tracks_multiple_tokens() {
    let engine = make_engine_v(cfg_with_rdma(80, 40));
    let inner = engine.inner.clone();
    let t0 = Instant::now();
    assert_eq!(inner.register_rdma_release(), 1);
    assert_eq!(inner.register_rdma_release(), 2);
    assert_eq!(inner.stats_map().get("rdma_pending_releases"), Some(&2.0));
    assert!(inner.take_ready_rdma_releases().is_empty());
    inner.await_rdma_releases();
    assert!(t0.elapsed() >= Duration::from_millis(100));
    assert_eq!(inner.take_ready_rdma_releases(), vec![1, 2]);
    assert_eq!(inner.stats_map().get("rdma_pending_releases"), Some(&0.0));
    // No pending tokens: await returns immediately.
    let t1 = Instant::now();
    inner.await_rdma_releases();
    assert!(t1.elapsed() < Duration::from_millis(50));
}

#[tokio::test]
async fn http_path_failures_never_issue_release_tokens() {
    let (url, _seen) = spawn_full_http_server(|_req| {
        FullResp::new(404)
            .header("Content-Length", "38")
            .body(b"<Error><Code>NoSuchKey</Code></Error>".to_vec())
    })
    .await;
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
        vec![url],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    )));
    let mut buf = vec![0u8; 8];
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
    *inner.slot_region.write().unwrap() = Some(region);
    // No RDMA transport: plain HTTP path.
    let job = make_get_job(&inner, vec![offload_key(33)]);
    let comp = get::run_get_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_NOT_FOUND]);
    assert_eq!(comp.release_token, 0);
    assert_eq!(inner.metrics.rdma_uncertain.load(Ordering::Relaxed), 0);
    assert!(engine.released_tokens().is_empty());
}

#[tokio::test]
async fn rdma_header_failure_falls_back_to_plain_http() {
    let body: Vec<u8> = (0..8).map(|i| 0x60u8 + i as u8).collect();
    let engine = make_engine_v(cfg_with_rdma(1000, 100));
    let inner = engine.inner.clone();
    let k = offload_key(34);
    let kid = key_id_string(&k).unwrap();
    let ns_id = inner.current_ns_id();
    let body_srv = body.clone();
    let (url, seen) = spawn_full_http_server(move |_req| {
        let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
        FullResp::new(200)
            .header("Content-Length", "8")
            .header("x-amz-meta-kv-ns", ns_id.clone())
            .header("x-amz-meta-kv-key", kid.clone())
            .header("x-amz-meta-kv-parent", "-")
            .header("x-amz-meta-kv-xxh3", xxh)
            .body(body_srv.clone())
    })
    .await;
    inner.ready.store(true, Ordering::SeqCst);
    inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
        vec![url],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    )));
    let mut buf = vec![0u8; 8];
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
    *inner.slot_region.write().unwrap() = Some(region);
    inner.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::failing()));
    let job = make_get_job(&inner, vec![k]);
    let comp = get::run_get_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(comp.release_token, 0);
    assert_eq!(&buf[..8], &body[..]);
    assert_eq!(inner.metrics.rdma_fallbacks.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.rdma_get_objects.load(Ordering::Relaxed), 0);
    let records = seen.lock().unwrap();
    assert_eq!(records.len(), 1);
    assert!(!records[0].headers.contains_key("x-rustfs-nixl-buffer"));
}

#[tokio::test]
async fn rdma_get_zero_length_row_accepts_omitted_bytes_header() {
    // expected_len 0: x-amz-rdma-bytes-transferred may be omitted.
    let engine = make_engine_v({
        let mut cfg = base_cfg();
        cfg["row_bytes"] = json!(0);
        cfg
    });
    let inner = engine.inner.clone();
    let inner_for_ns = inner.clone();
    // Force a zero-byte row region (row_bytes from Engine::new arg is 8,
    // so this exercises the spec path directly through S3Store).
    let _ = inner_for_ns;
    let mut dst = Vec::new();
    let ns_id = inner.current_ns_id();
    let spec = GetSpec {
        expected_len: 0,
        ns_id: &ns_id,
        key_id: "kid",
        parent: "-",
        mac_key: None,
    };
    let empty_xxh = kvs3_common::xxh3::xxh3_hex(&[]);
    let ns_srv = ns_id.clone();
    let xxh_srv = empty_xxh.clone();
    let (_url, _seen) = spawn_full_http_server(move |_req| {
        FullResp::new(200)
            .header("Content-Length", "0")
            .header("x-amz-rdma-reply", "200")
            .header("x-amz-meta-kv-ns", ns_srv.clone())
            .header("x-amz-meta-kv-key", "kid")
            .header("x-amz-meta-kv-parent", "-")
            .header("x-amz-meta-kv-xxh3", xxh_srv.clone())
    })
    .await;
    let s3 = S3Store::new(vec![_url], "kv-test-bucket", "us-east-1", s3_creds());
    let headers = kvs3_common::s3::RdmaHeaders {
        agent: "sim".into(),
        metadata: "c2ltLW1k".into(),
        buffer: "dram:0:0x1000:0".into(),
    };
    let outcome = s3
        .get_into_rdma("kv-test-bucket", "k", &spec, &mut dst, Some(&headers))
        .await;
    let resp = outcome.result.unwrap();
    assert!(resp.rdma);
    assert_eq!(resp.bytes_read, 0);
    assert_eq!(resp.xxh3, empty_xxh);
}

fn put_test_engine(
    cfg: Value,
    kv_url: Option<&str>,
    s3_url: &str,
    rows: usize,
) -> (Engine, Arc<EngineInner>, Vec<u8>) {
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    {
        let mut c = inner.control.lock().unwrap();
        if let Some(url) = kv_url {
            c.kvcat = Some(Arc::new(KvcatClient::new(url, None)));
        }
        c.s3 = Some(Arc::new(S3Store::new(
            vec![s3_url.to_string()],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
    }
    let rows = rows.max(1);
    let mut buf = vec![0u8; rows * 8];
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), rows, 8) });
    *inner.slot_region.write().unwrap() = Some(region);
    (engine, inner, buf)
}

#[tokio::test]
async fn write_budget_denied_skips_job_without_breaker_and_counts() {
    let (kv_url, kv_seen) = spawn_http_server(|req| {
        if req.path.ends_with("/claim") {
            (200, br#"{"results":["granted"]}"#.to_vec())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let (s3_url, _s3_seen) = spawn_http_server(|req| {
        if req.method == "PUT" {
            (200, Vec::new())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let mut cfg = base_cfg();
    cfg["write_policy"]["static_rate_bytes_s"] = json!(1);
    cfg["write_policy"]["write_burst_bytes"] = json!(8);
    let (_engine, inner, _buf) = put_test_engine(cfg, Some(&kv_url), &s3_url, 2);
    // First 8-byte job consumes the whole initial bucket (8 -> 0).
    let comp = put::run_put_job(inner.clone(), make_put_job(&inner, vec![offload_key(1)])).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(comp.bytes, 8);
    assert_eq!(inner.metrics.write_budget_denied.load(Ordering::Relaxed), 0);
    // A 2-key (16 B) job cannot fit within overdraft: valid keys skip and
    // the invalid key remains FAIL_LOCAL.
    let keys = vec![offload_key(2), b"bad".to_vec()];
    let comp2 = put::run_put_job(inner.clone(), make_put_job(&inner, keys)).await;
    assert_eq!(comp2.failures, vec![FAIL_SKIPPED, FAIL_LOCAL]);
    assert_eq!(comp2.ok, vec![false, false]);
    assert_eq!(comp2.bytes, 0);
    assert_eq!(comp2.release_token, 0);
    assert_eq!(inner.metrics.write_budget_denied.load(Ordering::Relaxed), 1);
    let stats = inner.stats_map();
    assert_eq!(stats.get("write_budget_denied"), Some(&1.0));
    assert_eq!(stats.get("write_budget_enforced"), Some(&1.0));
    // Budget denial is not a storage-layer error.
    let now_s = mono_now_ms() as f64 / 1000.0;
    assert_eq!(
        inner.write_breaker.lock().unwrap().window_counts(now_s).1,
        0
    );
    let claims = kv_seen
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.path.ends_with("/claim"))
        .count();
    assert_eq!(claims, 1);
    assert_eq!(inner.control.lock().unwrap().pending_publishes.len(), 1);
    assert_eq!(inner.budget.lock().unwrap().inflight_write_bytes, 0);
}

#[tokio::test]
async fn write_budget_refunds_unwritten_bytes_on_partial_failure_and_cancel() {
    let keys = vec![offload_key(1), offload_key(2), offload_key(3)];
    let kids: Vec<String> = keys.iter().map(|k| key_id_string(k).unwrap()).collect();
    let (kv_url, _kv_seen) = spawn_http_server(|req| {
        if req.path.ends_with("/claim") {
            (
                200,
                br#"{"results":["granted","granted","granted"]}"#.to_vec(),
            )
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let kids_srv = kids.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            let kids = kids_srv.clone();
            tokio::spawn(async move {
                let bytes = read_http_request(&mut s).await;
                let text = String::from_utf8_lossy(&bytes);
                let first = text.lines().next().unwrap_or("");
                let path = first.split(' ').nth(1).unwrap_or("");
                if path.contains(&kids[0]) {
                    let _ = s
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                } else if path.contains(&kids[1]) {
                    let _ = s
                            .write_all(
                                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                            )
                            .await;
                } else {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    let _ = s
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                }
            });
        }
    });
    let mut cfg = base_cfg();
    cfg["write_policy"]["static_rate_bytes_s"] = json!(1);
    cfg["write_policy"]["write_burst_bytes"] = json!(10_000);
    let (_engine, inner, _buf) =
        put_test_engine(cfg.clone(), Some(&kv_url), &format!("http://{addr}"), 3);
    let mut job = make_put_job(&inner, keys);
    job.deadline = Instant::now() + Duration::from_millis(200);
    let comp = tokio::time::timeout(Duration::from_secs(3), put::run_put_job(inner.clone(), job))
        .await
        .unwrap();
    assert_eq!(comp.failures, vec![FAIL_OK, FAIL_CONFIG, FAIL_CANCELLED]);
    assert_eq!(comp.bytes, 8);
    // 24 B reserved, 8 B consumed -> 16 B refunded.
    assert_eq!(
        inner
            .metrics
            .write_budget_refunded_bytes
            .load(Ordering::Relaxed),
        16
    );
    let tokens = inner.budget.lock().unwrap().available_write(mono_now_ms());
    assert!((tokens - (10_000.0 - 8.0)).abs() < 5.0, "tokens={tokens}");

    // Full cancellation refunds the entire reservation.
    let (kv_url2, _kv_seen2) = spawn_http_server(|req| {
        if req.path.ends_with("/claim") {
            (200, br#"{"results":["granted","granted"]}"#.to_vec())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let hang = spawn_hanging_server().await;
    let (_engine2, inner2, _buf2) = put_test_engine(cfg, Some(&kv_url2), &hang, 2);
    let mut job2 = make_put_job(&inner2, vec![offload_key(31), offload_key(32)]);
    job2.deadline = Instant::now() + Duration::from_millis(100);
    let comp2 = tokio::time::timeout(
        Duration::from_secs(3),
        put::run_put_job(inner2.clone(), job2),
    )
    .await
    .unwrap();
    assert!(comp2.failures.iter().all(|f| *f == FAIL_CANCELLED));
    assert_eq!(comp2.bytes, 0);
    assert_eq!(
        inner2
            .metrics
            .write_budget_refunded_bytes
            .load(Ordering::Relaxed),
        16
    );
    let tokens2 = inner2.budget.lock().unwrap().available_write(mono_now_ms());
    assert!((tokens2 - 10_000.0).abs() < 5.0, "tokens2={tokens2}");
}

#[tokio::test]
async fn write_budget_refunded_on_claim_failure_and_next_job_succeeds() {
    let (s3_url, _s3_seen) = spawn_http_server(|req| {
        if req.method == "PUT" {
            (200, Vec::new())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let mut cfg = base_cfg();
    cfg["write_policy"]["static_rate_bytes_s"] = json!(1);
    cfg["write_policy"]["write_burst_bytes"] = json!(8);
    let (_engine, inner, _buf) = put_test_engine(cfg, Some("http://127.0.0.1:1"), &s3_url, 1);
    let comp = put::run_put_job(inner.clone(), make_put_job(&inner, vec![offload_key(1)])).await;
    assert_eq!(comp.failures, vec![FAIL_SKIPPED]);
    assert_eq!(comp.bytes, 0);
    assert_eq!(inner.control.lock().unwrap().pending_releases.len(), 1);
    assert_eq!(
        inner
            .metrics
            .write_budget_refunded_bytes
            .load(Ordering::Relaxed),
        8
    );
    let tokens = inner.budget.lock().unwrap().available_write(mono_now_ms());
    assert!(tokens > 7.9 && tokens <= 8.0, "tokens={tokens}");

    // The refunded budget allows a later valid job to take its tokens.
    let (kv_url, _kv_seen) = spawn_http_server(|req| {
        if req.path.ends_with("/claim") {
            (200, br#"{"results":["granted"]}"#.to_vec())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    inner.control.lock().unwrap().kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
    let comp2 = put::run_put_job(inner.clone(), make_put_job(&inner, vec![offload_key(2)])).await;
    assert_eq!(comp2.failures, vec![FAIL_OK]);
    assert_eq!(comp2.bytes, 8);
    assert_eq!(
        inner
            .metrics
            .write_budget_refunded_bytes
            .load(Ordering::Relaxed),
        8
    );
}

#[tokio::test]
async fn write_budget_disabled_bypasses_low_budget() {
    let (kv_url, kv_seen) = spawn_http_server(|req| {
        if req.path.ends_with("/claim") {
            (200, br#"{"results":["granted"]}"#.to_vec())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let (s3_url, _s3_seen) = spawn_http_server(|req| {
        if req.method == "PUT" {
            (200, Vec::new())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let mut cfg = base_cfg();
    cfg["write_policy"]["static_rate_bytes_s"] = json!(1);
    cfg["write_policy"]["write_burst_bytes"] = json!(8);
    cfg["write_policy"]["enforce_write_budget"] = json!(false);
    let (_engine, inner, _buf) = put_test_engine(cfg, Some(&kv_url), &s3_url, 1);
    for i in 0..4u8 {
        let comp = put::run_put_job(
            inner.clone(),
            make_put_job(&inner, vec![offload_key(10 + i)]),
        )
        .await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(comp.bytes, 8);
    }
    assert_eq!(inner.metrics.write_budget_denied.load(Ordering::Relaxed), 0);
    assert_eq!(
        inner
            .metrics
            .write_budget_refunded_bytes
            .load(Ordering::Relaxed),
        0
    );
    assert_eq!(inner.stats_map().get("write_budget_enforced"), Some(&0.0));
    let claims = kv_seen
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.path.ends_with("/claim"))
        .count();
    assert_eq!(claims, 4);
}

#[test]
fn presence_compaction_threshold_helper() {
    assert!(!should_compact_presence(0, 0, Duration::from_secs(3600)));
    assert!(!should_compact_presence(4095, 0, Duration::from_secs(1)));
    assert!(should_compact_presence(4096, 0, Duration::from_secs(1)));
    // max(4096, filter_keys/4): filter 400 -> threshold 4096 still.
    assert!(!should_compact_presence(4095, 400, Duration::from_secs(1)));
    // filter_keys/4 above 4096 raises the threshold.
    assert!(!should_compact_presence(
        20_000,
        80_004,
        Duration::from_secs(1)
    ));
    assert!(should_compact_presence(
        20_001,
        80_004,
        Duration::from_secs(1)
    ));
    assert!(!should_compact_presence(1, 0, Duration::from_secs(599)));
    assert!(should_compact_presence(1, 0, Duration::from_secs(600)));
}

#[tokio::test]
async fn presence_compaction_applies_snapshot_and_prunes_deltas() {
    let ns_id = "ns-placeholder".to_string();
    let k1 = offload_key(21);
    let kid1 = key_id_string(&k1).unwrap();
    let filter = Fuse16::build(&[kid1.as_bytes().to_vec()]).unwrap();
    let snap = Snapshot {
        ns: ns_id.clone(),
        seq: 20,
        keys: 1,
        filter: Some(filter.to_snapshot()),
        built_at_ms: 0,
    };
    let bin = encode_snapshot_binary(&snap).unwrap();
    let bin_srv = bin.clone();
    let (kv_url, _seen) = spawn_http_server(move |req| {
        if req.method == "GET" && req.path.ends_with("/snapshot") {
            (200, bin_srv.clone())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    inner.control.lock().unwrap().seq = 10;
    {
        let mut p = inner.presence.write().unwrap();
        p.apply_snapshot(
            10,
            Some(Fuse16::build(&[kid1.as_bytes().to_vec()]).unwrap()),
            1,
        );
        for i in 0..5000u32 {
            p.apply_add(&format!("extra-{i}"), 11);
        }
    }
    assert!(!engine.maybe_present(&offload_key(22)));
    let kvcat = Arc::new(KvcatClient::new(&kv_url, None));
    let s3 = Arc::new(S3Store::new(
        vec!["http://127.0.0.1:9".into()],
        "kvcat-meta",
        "us-east-1",
        s3_creds(),
    ));
    let mut last = Instant::now();
    let compacted = maybe_compact_presence(&inner, &kvcat, &s3, &ns_id, "", &mut last).await;
    assert!(compacted);
    assert_eq!(inner.control.lock().unwrap().seq, 20);
    assert_eq!(inner.presence.read().unwrap().add_count(), 0);
    assert!(engine.maybe_present(&k1));
    assert!(!engine.maybe_present(&offload_key(22)));
    assert!(last.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn presence_compaction_failure_keeps_state_and_ready() {
    let (kv_bad, _seen) = spawn_http_server(|_| (500, b"{}".to_vec())).await;
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    inner.control.lock().unwrap().seq = 5;
    {
        let mut p = inner.presence.write().unwrap();
        p.apply_snapshot(5, Some(Fuse16::build(&[b"a".to_vec()]).unwrap()), 1);
        for i in 0..4500u32 {
            p.apply_add(&format!("f-{i}"), 6);
        }
    }
    let kvcat = Arc::new(KvcatClient::new(&kv_bad, None));
    let s3 = Arc::new(S3Store::new(
        vec!["http://127.0.0.1:9".into()],
        "kvcat-meta",
        "us-east-1",
        s3_creds(),
    ));
    let mut last = Instant::now() - Duration::from_secs(700);
    let compacted =
        maybe_compact_presence(&inner, &kvcat, &s3, "ns-placeholder", "", &mut last).await;
    assert!(!compacted);
    assert!(last.elapsed() >= Duration::from_secs(600));
    assert_eq!(inner.control.lock().unwrap().seq, 5);
    assert_eq!(inner.presence.read().unwrap().add_count(), 4500);
    assert!(inner.ready.load(Ordering::Relaxed));

    // A snapshot behind control.seq must not regress state.
    let ns_id = "ns-placeholder";
    let old_filter = Fuse16::build(&[b"old".to_vec()]).unwrap();
    let old_snap = Snapshot {
        ns: ns_id.to_string(),
        seq: 4,
        keys: 1,
        filter: Some(old_filter.to_snapshot()),
        built_at_ms: 0,
    };
    let old_bin = encode_snapshot_binary(&old_snap).unwrap();
    let (kv_old, _seen2) = spawn_http_server(move |req| {
        if req.path.ends_with("/snapshot") {
            (200, old_bin.clone())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let kvcat2 = Arc::new(KvcatClient::new(&kv_old, None));
    let mut last2 = Instant::now();
    let compacted2 = maybe_compact_presence(&inner, &kvcat2, &s3, ns_id, "", &mut last2).await;
    assert!(!compacted2);
    assert_eq!(inner.control.lock().unwrap().seq, 5);
    assert_eq!(inner.presence.read().unwrap().add_count(), 4500);
}

#[tokio::test]
async fn advisory_claim_runs_concurrently_with_upload_and_publishes() {
    let claim_time = Arc::new(Mutex::new(None));
    let claim_time_srv = claim_time.clone();
    let (kv_url, _kv_seen) = spawn_full_http_server(move |req| {
        if req.path.ends_with("/claim") {
            *claim_time_srv.lock().unwrap() = Some(Instant::now());
            FullResp::new(200)
                .body(br#"{"results":["granted"]}"#.to_vec())
                .delay(Duration::from_millis(150))
        } else {
            FullResp::new(404).body(b"{}".to_vec())
        }
    })
    .await;
    let s3_time = Arc::new(Mutex::new(None));
    let s3_time_srv = s3_time.clone();
    let (s3_url, _s3_seen) = spawn_full_http_server(move |req| {
        if req.method == "PUT" {
            *s3_time_srv.lock().unwrap() = Some(Instant::now());
            FullResp::new(200)
        } else {
            FullResp::new(404).body(b"{}".to_vec())
        }
    })
    .await;
    let mut cfg = base_cfg();
    cfg["write_policy"]["claim_mode"] = json!("advisory");
    let (_engine, inner, _buf) = put_test_engine(cfg, Some(&kv_url), &s3_url, 1);
    let comp = tokio::time::timeout(
        Duration::from_secs(2),
        put::run_put_job(inner.clone(), make_put_job(&inner, vec![offload_key(41)])),
    )
    .await
    .unwrap();
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(comp.bytes, 8);
    assert_eq!(inner.control.lock().unwrap().pending_publishes.len(), 1);
    assert!(inner.control.lock().unwrap().pending_releases.is_empty());
    assert_eq!(inner.presence.read().unwrap().own_write_count(), 1);
    let ct = claim_time.lock().unwrap().unwrap();
    let st = s3_time.lock().unwrap().unwrap();
    assert!(
        st < ct + Duration::from_millis(120),
        "upload waited for claim: claim={ct:?}, s3={st:?}"
    );
}

#[tokio::test]
async fn advisory_claim_failure_aborts_uploads_and_releases() {
    let (kv_url, kv_seen) = spawn_http_server(|req| {
        if req.path.ends_with("/claim/release") {
            (200, br#"{"released":2}"#.to_vec())
        } else if req.path.ends_with("/claim") {
            (500, b"{}".to_vec())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let (s3_url, s3_seen) = spawn_http_server(|req| {
        if req.method == "PUT" {
            (200, Vec::new())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let mut cfg = base_cfg();
    cfg["write_policy"]["claim_mode"] = json!("advisory");
    cfg["write_policy"]["static_rate_bytes_s"] = json!(1);
    cfg["write_policy"]["write_burst_bytes"] = json!(10_000);
    let (_engine, inner, _buf) = put_test_engine(cfg.clone(), Some(&kv_url), &s3_url, 2);
    let keys = vec![offload_key(51), offload_key(52)];
    let kids: Vec<String> = keys.iter().map(|k| key_id_string(k).unwrap()).collect();
    let comp = tokio::time::timeout(
        Duration::from_secs(2),
        put::run_put_job(inner.clone(), make_put_job(&inner, keys)),
    )
    .await
    .unwrap();
    assert_eq!(comp.failures, vec![FAIL_SKIPPED, FAIL_SKIPPED]);
    assert_eq!(comp.ok, vec![false, false]);
    assert_eq!(comp.bytes, 0);
    assert!(inner.control.lock().unwrap().pending_publishes.is_empty());
    assert_eq!(inner.control.lock().unwrap().pending_releases.len(), 2);
    assert_eq!(inner.presence.read().unwrap().own_write_count(), 0);
    assert_eq!(
        inner
            .metrics
            .write_budget_refunded_bytes
            .load(Ordering::Relaxed),
        16
    );
    // Uploads were attempted before claim reconciliation, then discarded.
    assert_eq!(
        s3_seen
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.method == "PUT")
            .count(),
        2
    );
    assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 2);
    assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 16);
    assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 16);
    assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 16);
    assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 0);
    assert!(flush_pending_publishes(&inner).await);
    assert!(inner.control.lock().unwrap().pending_releases.is_empty());
    {
        let seen = kv_seen.lock().unwrap();
        let rel: Vec<&ReqRecord> = seen
            .iter()
            .filter(|r| r.path.ends_with("/claim/release"))
            .collect();
        assert_eq!(rel.len(), 1);
        let body: Value = serde_json::from_slice(&rel[0].body).unwrap();
        let released: Vec<String> = body["keys"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert_eq!(released, kids);
    }

    // Timeout path: hanging claim times out at job deadline -> abort.
    let hang = spawn_hanging_server().await;
    let (s3_url2, _s3_seen2) = spawn_http_server(|req| {
        if req.method == "PUT" {
            (200, Vec::new())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let (_engine2, inner2, _buf2) = put_test_engine(cfg, Some(&hang), &s3_url2, 1);
    let mut job = make_put_job(&inner2, vec![offload_key(53)]);
    job.deadline = Instant::now() + Duration::from_millis(180);
    let t0 = Instant::now();
    let comp2 = tokio::time::timeout(
        Duration::from_secs(2),
        put::run_put_job(inner2.clone(), job),
    )
    .await
    .unwrap();
    assert!(t0.elapsed() < Duration::from_millis(900));
    assert_eq!(comp2.failures, vec![FAIL_SKIPPED]);
    assert_eq!(comp2.bytes, 0);
    assert!(inner2.control.lock().unwrap().pending_publishes.is_empty());
    assert_eq!(inner2.control.lock().unwrap().pending_releases.len(), 1);
    assert_eq!(inner2.metrics.put_attempts.load(Ordering::Relaxed), 1);
    assert_eq!(inner2.metrics.put_attempt_bytes.load(Ordering::Relaxed), 8);
    assert_eq!(inner2.metrics.bytes_put.load(Ordering::Relaxed), 8);
    assert_eq!(inner2.metrics.put_orphan_bytes.load(Ordering::Relaxed), 8);
}

#[tokio::test]
async fn advisory_claim_status_mapping_and_local_skip_release() {
    let (kv_url, _kv_seen) = spawn_http_server(|req| {
        if req.path.ends_with("/claim") {
            (
                200,
                br#"{"results":["granted","exists","busy","granted"]}"#.to_vec(),
            )
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let (s3_url, s3_seen) = spawn_http_server(|req| {
        if req.method == "PUT" {
            (200, Vec::new())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let mut cfg = base_cfg();
    cfg["write_policy"]["claim_mode"] = json!("advisory");
    let (_engine, inner, _buf) = put_test_engine(cfg, Some(&kv_url), &s3_url, 4);
    let keys = vec![
        offload_key(61),
        offload_key(62),
        offload_key(63),
        offload_key(64),
    ];
    let kids: Vec<String> = keys.iter().map(|k| key_id_string(k).unwrap()).collect();
    // k1 is locally present, so it is skipped (not uploaded) yet the claim
    // returns Granted, which must be released.
    inner.presence.write().unwrap().apply_add_raw(&keys[0], 1);
    let comp = tokio::time::timeout(
        Duration::from_secs(2),
        put::run_put_job(inner.clone(), make_put_job(&inner, keys)),
    )
    .await
    .unwrap();
    assert_eq!(
        comp.failures,
        vec![FAIL_SKIPPED, FAIL_SKIPPED, FAIL_SKIPPED, FAIL_OK]
    );
    assert_eq!(comp.ok, vec![true, true, false, true]);
    assert_eq!(comp.bytes, 8);
    assert_eq!(
        s3_seen
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.method == "PUT")
            .count(),
        3
    );
    {
        let ctrl = inner.control.lock().unwrap();
        assert_eq!(ctrl.pending_publishes.len(), 1);
        assert_eq!(ctrl.pending_publishes.obj(0).unwrap().key, kids[3]);
        assert_eq!(ctrl.pending_releases.len(), 1);
        assert_eq!(ctrl.pending_releases[0].1, kids[0]);
    }
    assert_eq!(inner.presence.read().unwrap().own_write_count(), 1);
    // Uploaded Exists/Busy keys are discarded and counted as orphans.
    assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 3);
    assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 24);
    assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 24);
    assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 16);
    assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 0);
    // 32 B reserved, 8 B consumed -> 24 B refunded.
    assert_eq!(
        inner
            .metrics
            .write_budget_refunded_bytes
            .load(Ordering::Relaxed),
        24
    );
}

#[tokio::test]
async fn advisory_claim_failure_with_allow_unclaimed_publishes_uploads() {
    let (kv_url, _kv_seen) = spawn_http_server(|req| {
        if req.path.ends_with("/claim") {
            (500, b"{}".to_vec())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let (s3_url, _s3_seen) = spawn_http_server(|req| {
        if req.method == "PUT" {
            (200, Vec::new())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let mut cfg = base_cfg();
    cfg["write_policy"]["claim_mode"] = json!("advisory");
    cfg["write_policy"]["allow_unclaimed_writes"] = json!(true);
    let (_engine, inner, _buf) = put_test_engine(cfg, Some(&kv_url), &s3_url, 2);
    let keys = vec![offload_key(71), offload_key(72)];
    let comp = tokio::time::timeout(
        Duration::from_secs(2),
        put::run_put_job(inner.clone(), make_put_job(&inner, keys)),
    )
    .await
    .unwrap();
    assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
    assert_eq!(comp.ok, vec![true, true]);
    assert_eq!(comp.bytes, 16);
    assert_eq!(inner.control.lock().unwrap().pending_publishes.len(), 2);
    assert!(inner.control.lock().unwrap().pending_releases.is_empty());
    assert_eq!(inner.presence.read().unwrap().own_write_count(), 2);
}

#[test]
fn publish_queue_merge_keeps_latest_duplicate_and_capacity_semantics() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    let mk = |key: &str, len: u32| ObjMeta {
        key: key.into(),
        len,
        pos: 0,
        parent: "-".into(),
        class: "auto".into(),
        xxh3: "00".into(),
        durability: String::new(),
        seg: String::new(),
        seg_off: 0,
        mac: String::new(),
    };
    let ns = inner.current_ns_id();
    inner.enqueue_publishes(&ns, vec![mk("k1", 8), mk("k1", 16)]);
    {
        let c = inner.control.lock().unwrap();
        assert_eq!(c.pending_publishes.len(), 1);
        assert_eq!(c.pending_publishes.obj(0).unwrap().len, 16);
    }
    inner.enqueue_publishes(&ns, vec![mk("k1", 24), mk("k2", 8)]);
    {
        let c = inner.control.lock().unwrap();
        assert_eq!(c.pending_publishes.len(), 2);
        let k1 = c
            .pending_publishes
            .iter()
            .find(|(_, o)| o.key == "k1")
            .unwrap();
        assert_eq!(k1.1.len, 24);
    }
    // Same key under a different ns is a distinct entry.
    inner.enqueue_publishes("other-ns", vec![mk("k1", 32)]);
    assert_eq!(inner.control.lock().unwrap().pending_publishes.len(), 3);
    // Flush-side dedupe keeps the later queue entry per (ns, key).
    let deduped = dedupe_publish_queue(vec![
        (ns.clone(), mk("a", 1)),
        ("other-ns".into(), mk("a", 2)),
        (ns.clone(), mk("a", 3)),
    ]);
    assert_eq!(deduped.len(), 2);
    assert_eq!(deduped[0].1.len, 3);
    assert_eq!(deduped[1].1.len, 2);
    // Older requeue keeps the newer existing entry; newer incoming wins.
    let mut q = vec![(ns.clone(), mk("x", 99))];
    assert_eq!(
        merge_publish_into(&mut q, vec![(ns.clone(), mk("x", 1))], false),
        0
    );
    assert_eq!(q[0].1.len, 99);
    assert_eq!(
        merge_publish_into(&mut q, vec![(ns.clone(), mk("x", 5))], true),
        0
    );
    assert_eq!(q[0].1.len, 5);
}

#[tokio::test]
async fn publish_batch_limits_count_bytes_and_keeps_order() {
    let mk = |key: String| ObjMeta {
        key,
        len: 8,
        pos: 0,
        parent: "-".into(),
        class: "auto".into(),
        xxh3: "00".into(),
        durability: String::new(),
        seg: String::new(),
        seg_off: 0,
        mac: String::new(),
    };
    let ns = "ns-b";
    let orig: Vec<(String, ObjMeta)> = (0..600)
        .map(|i| (ns.to_string(), mk(format!("k{i}"))))
        .collect();
    let (matched, keep, stale) = select_publish_batch(orig, ns);
    assert_eq!(matched.len(), 500);
    assert_eq!(matched[0].key, "k0");
    assert_eq!(matched[499].key, "k499");
    assert_eq!(keep.len(), 100);
    assert_eq!(keep[0].1.key, "k500");
    assert_eq!(keep[99].1.key, "k599");
    assert_eq!(stale, 0);
    // ~1MiB byte cap: ~300071 B entries -> 3 fit, 4th stays in order.
    let big: Vec<(String, ObjMeta)> = (0..4u32)
        .map(|i| {
            let mut k = i.to_string();
            k.push_str(&"q".repeat(300_000 - k.len()));
            (ns.to_string(), mk(k))
        })
        .collect();
    let (matched_b, keep_b, _) = select_publish_batch(big, ns);
    assert_eq!(matched_b.len(), 3);
    assert_eq!(keep_b.len(), 1);
    // At least one entry is always selected even if it exceeds the cap.
    let huge = vec![
        (ns.to_string(), mk("z".repeat(1_200_000))),
        (ns.to_string(), mk("small".to_string())),
    ];
    let (matched_h, keep_h, _) = select_publish_batch(huge, ns);
    assert_eq!(matched_h.len(), 1);
    assert_eq!(keep_h.len(), 1);
    assert_eq!(keep_h[0].1.key, "small");
    // Stale-ns entries dropped and reported separately.
    let mixed = vec![
        ("old".to_string(), mk("old1".to_string())),
        (ns.to_string(), mk("cur".to_string())),
        ("old".to_string(), mk("old2".to_string())),
    ];
    let (matched_m, keep_m, stale_m) = select_publish_batch(mixed, ns);
    assert_eq!(matched_m.len(), 1);
    assert!(keep_m.is_empty());
    assert_eq!(stale_m, 2);

    // Integration: flush sends 500 then the remaining 100.
    let (kv_url, kv_seen) = spawn_http_server(|req| {
        if req.path.ends_with("/publish") {
            (200, br#"{"published":500,"skipped":0}"#.to_vec())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.control.lock().unwrap().kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
    let ns_now = inner.current_ns_id();
    let objs: Vec<ObjMeta> = (0..600).map(|i| mk(format!("j{i}"))).collect();
    inner.enqueue_publishes(&ns_now, objs);
    assert!(flush_pending_publishes(&inner).await);
    assert_eq!(inner.control.lock().unwrap().pending_publishes.len(), 100);
    assert!(flush_pending_publishes(&inner).await);
    assert!(inner.control.lock().unwrap().pending_publishes.is_empty());
    let seen = kv_seen.lock().unwrap();
    let pubs: Vec<&ReqRecord> = seen
        .iter()
        .filter(|r| r.path.ends_with("/publish"))
        .collect();
    assert_eq!(pubs.len(), 2);
    let req1: PublishRequest = serde_json::from_slice(&pubs[0].body).unwrap();
    let req2: PublishRequest = serde_json::from_slice(&pubs[1].body).unwrap();
    assert_eq!(req1.objs.len(), 500);
    assert_eq!(req2.objs.len(), 100);
}

#[tokio::test]
async fn publish_failure_retries_unlimited_and_recovers_with_backoff_helper() {
    assert_eq!(next_publish_backoff_ms(0), 500);
    assert_eq!(next_publish_backoff_ms(500), 1000);
    assert_eq!(next_publish_backoff_ms(1000), 2000);
    assert_eq!(next_publish_backoff_ms(16_000), 30_000);
    assert_eq!(next_publish_backoff_ms(30_000), 30_000);
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_srv = calls.clone();
    let (kv_url, _seen) = spawn_http_server(move |req| {
        if req.path.ends_with("/publish") {
            let n = calls_srv.fetch_add(1, Ordering::SeqCst) + 1;
            if n <= 5 {
                (500, b"{}".to_vec())
            } else {
                (200, br#"{"published":1,"skipped":0}"#.to_vec())
            }
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.control.lock().unwrap().kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
    let ns_now = inner.current_ns_id();
    let obj = ObjMeta {
        key: "retry-k".into(),
        len: 8,
        pos: 0,
        parent: "-".into(),
        class: "auto".into(),
        xxh3: "00".into(),
        durability: String::new(),
        seg: String::new(),
        seg_off: 0,
        mac: String::new(),
    };
    inner.enqueue_publishes(&ns_now, vec![obj]);
    for _ in 0..5 {
        assert!(!flush_pending_publishes(&inner).await);
        assert_eq!(inner.control.lock().unwrap().pending_publishes.len(), 1);
        assert_eq!(inner.metrics.dropped_publishes.load(Ordering::Relaxed), 0);
    }
    assert!(flush_pending_publishes(&inner).await);
    assert!(inner.control.lock().unwrap().pending_publishes.is_empty());
    assert_eq!(calls.load(Ordering::SeqCst), 6);
    assert_eq!(inner.metrics.dropped_publishes.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn publish_drops_classified_stale_ns_and_queue_full() {
    let mk = |key: String| ObjMeta {
        key,
        len: 8,
        pos: 0,
        parent: "-".into(),
        class: "auto".into(),
        xxh3: "00".into(),
        durability: String::new(),
        seg: String::new(),
        seg_off: 0,
        mac: String::new(),
    };
    let engine = make_engine();
    let inner = engine.inner.clone();
    let ns_now = inner.current_ns_id();
    let objs: Vec<ObjMeta> = (0..(PENDING_PUBLISHES_CAP + 3))
        .map(|i| mk(format!("f{i}")))
        .collect();
    inner.enqueue_publishes(&ns_now, objs);
    assert_eq!(
        inner.control.lock().unwrap().pending_publishes.len(),
        PENDING_PUBLISHES_CAP
    );
    assert_eq!(inner.metrics.dropped_publishes.load(Ordering::Relaxed), 3);
    assert_eq!(
        inner
            .metrics
            .dropped_publishes_queue_full
            .load(Ordering::Relaxed),
        3
    );
    assert_eq!(
        inner
            .metrics
            .dropped_publishes_stale_ns
            .load(Ordering::Relaxed),
        0
    );
    // Dropped queue-full publishes count their logical lengths as orphans.
    assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 24);
    // Replacing an existing key at capacity does not drop.
    inner.enqueue_publishes(&ns_now, vec![mk("f0".to_string())]);
    assert_eq!(inner.metrics.dropped_publishes.load(Ordering::Relaxed), 3);
    assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 24);

    let engine2 = make_engine();
    let inner2 = engine2.inner.clone();
    inner2.enqueue_publishes("stale-ns", vec![mk("s1".to_string()), mk("s2".to_string())]);
    assert!(flush_pending_publishes(&inner2).await);
    assert!(inner2.control.lock().unwrap().pending_publishes.is_empty());
    assert_eq!(inner2.metrics.dropped_publishes.load(Ordering::Relaxed), 2);
    assert_eq!(
        inner2
            .metrics
            .dropped_publishes_stale_ns
            .load(Ordering::Relaxed),
        2
    );
    assert_eq!(
        inner2
            .metrics
            .dropped_publishes_queue_full
            .load(Ordering::Relaxed),
        0
    );
    assert_eq!(inner2.metrics.put_orphan_bytes.load(Ordering::Relaxed), 16);
    let stats = inner2.stats_map();
    assert_eq!(stats.get("dropped_publishes_stale_ns"), Some(&2.0));
    assert_eq!(stats.get("dropped_publishes_queue_full"), Some(&0.0));
    assert_eq!(stats.get("put_orphan_bytes"), Some(&16.0));
}

fn cfg_with_rdma_adaptive(threshold: u32, cooldown_ms: u64, adaptive: bool) -> Value {
    let mut cfg = cfg_with_rdma(1000, 100);
    cfg["rdma"]["adaptive_fallback"] = json!(adaptive);
    cfg["rdma"]["decline_threshold"] = json!(threshold);
    cfg["rdma"]["fallback_cooldown_ms"] = json!(cooldown_ms);
    cfg
}

pub(crate) fn ensure_python() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(pyo3::prepare_freethreaded_python);
}

fn prefetch_test_body(i: u8) -> Vec<u8> {
    (0..8)
        .map(|j| i.wrapping_mul(17).wrapping_add(j as u8))
        .collect()
}

async fn wait_prefetch_ready(inner: &Arc<EngineInner>, key: &[u8], timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        let ready = {
            let c = inner.prefetch.lock().unwrap();
            matches!(
                c.entries.get(key).map(|e| &e.state),
                Some(PrefetchState::Ready { .. })
            )
        };
        if ready {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn wait_prefetch_absent(inner: &Arc<EngineInner>, key: &[u8], timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        let absent = {
            let c = inner.prefetch.lock().unwrap();
            !c.entries.contains_key(key)
        };
        if absent {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn prefetch_hits_serve_get_without_second_s3_request() {
    ensure_python();
    let b0 = prefetch_test_body(1);
    let b1 = prefetch_test_body(2);
    let k0 = offload_key(40);
    let k1 = offload_key(41);
    let (kb, ko) = pack_keys(vec![k0.clone(), k1.clone()]);
    let (pb, po) = pack_keys(vec![Vec::new(), k0.clone()]);
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    *inner.rt_handle.lock().unwrap() = Some(tokio::runtime::Handle::current());
    let ns_id = inner.current_ns_id();
    let kid0 = key_id_string(&k0).unwrap();
    let kid1 = key_id_string(&k1).unwrap();
    let obj0 = kvs3_common::key::object_key_from_offload(&ns_id, &k0).unwrap();
    let obj1 = kvs3_common::key::object_key_from_offload(&ns_id, &k1).unwrap();
    let xxh0 = kvs3_common::xxh3::xxh3_hex(&b0);
    let xxh1 = kvs3_common::xxh3::xxh3_hex(&b1);
    let entries = vec![
        (
            obj0.clone(),
            kid0.clone(),
            "-".to_string(),
            b0.clone(),
            xxh0,
        ),
        (obj1.clone(), kid1.clone(), kid0.clone(), b1.clone(), xxh1),
    ];
    let ns_srv = ns_id.clone();
    let (url, seen) = spawn_full_http_server(move |req| {
        for (obj, kid, parent, body, xxh) in &entries {
            if req.path.contains(obj.as_str()) {
                return FullResp::new(200)
                    .header("Content-Length", body.len().to_string())
                    .header("x-amz-meta-kv-ns", ns_srv.clone())
                    .header("x-amz-meta-kv-key", kid.clone())
                    .header("x-amz-meta-kv-parent", parent.clone())
                    .header("x-amz-meta-kv-xxh3", xxh.clone())
                    .body(body.clone());
            }
        }
        FullResp::new(404).header("Content-Length", "0")
    })
    .await;
    inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
        vec![url],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    )));
    let mut buf = vec![0u8; 16];
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 2, 8) });
    *inner.slot_region.write().unwrap() = Some(region);

    // Submit twice: duplicate keys are skipped without extra S3 GETs.
    Python::with_gil(|py| {
        let kbpy = PyBytes::new(py, &kb);
        let pbpy = PyBytes::new(py, &pb);
        engine
            .submit_prefetch("req-w8".into(), &kbpy, ko.clone(), &pbpy, po.clone())
            .unwrap();
        engine
            .submit_prefetch("req-w8".into(), &kbpy, ko.clone(), &pbpy, po.clone())
            .unwrap();
    });
    assert!(wait_prefetch_ready(&inner, &k0, Duration::from_secs(2)).await);
    assert!(wait_prefetch_ready(&inner, &k1, Duration::from_secs(2)).await);
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert_eq!(inner.metrics.prefetch_requests.load(Ordering::Relaxed), 4);
    assert_eq!(inner.metrics.prefetch_drops.load(Ordering::Relaxed), 0);

    // submit_get via the FFI queue path, then run the queued job.
    engine
        .submit_get(
            5,
            vec![0, 1],
            vec![k0.clone(), k1.clone()],
            vec![4, 8],
            vec![Vec::new(), k0.clone()],
            0,
            5.0,
        )
        .unwrap();
    let job = {
        let mut q = inner.queue.lock().unwrap();
        q.reads.remove(0)
    };
    let comp = get::run_get_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
    assert_eq!(comp.ok, vec![true, true]);
    assert_eq!(comp.bytes, 16);
    assert_eq!(comp.release_token, 0);
    assert_eq!(&buf[0..8], &b0[..]);
    assert_eq!(&buf[8..16], &b1[..]);
    // No normal S3 GET was issued after the two prefetch requests.
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert_eq!(inner.metrics.prefetch_hits.load(Ordering::Relaxed), 2);
    assert_eq!(inner.metrics.prefetch_drops.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.bytes_get.load(Ordering::Relaxed), 16);
    // Cache hit copies into the slot, so it is not counted as zero-copy.
    assert_eq!(inner.metrics.zero_copy_objects.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.zero_copy_bytes.load(Ordering::Relaxed), 0);
    assert_eq!(inner.control.lock().unwrap().report_buf.access.len(), 2);
    assert!(inner.prefetch.lock().unwrap().entries.is_empty());
    let stats = inner.stats_map();
    assert_eq!(stats.get("prefetch_requests"), Some(&4.0));
    assert_eq!(stats.get("prefetch_hits"), Some(&2.0));
    assert_eq!(stats.get("prefetch_drops"), Some(&0.0));
}

#[tokio::test]
async fn prefetch_failures_are_not_cached_and_normal_get_succeeds() {
    ensure_python();
    for case in 0..3u8 {
        let body = prefetch_test_body(60 + case);
        let k = offload_key(60 + case);
        let kid = key_id_string(&k).unwrap();
        let engine = make_engine();
        let inner = engine.inner.clone();
        inner.ready.store(true, Ordering::SeqCst);
        *inner.rt_handle.lock().unwrap() = Some(tokio::runtime::Handle::current());
        let ns_id = inner.current_ns_id();
        let obj_key = kvs3_common::key::object_key_from_offload(&ns_id, &k).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_srv = calls.clone();
        let body_srv = body.clone();
        let ns_srv = ns_id.clone();
        let kid_srv = kid.clone();
        let obj_srv = obj_key.clone();
        let (url, seen) = spawn_full_http_server(move |req| {
            if !req.path.contains(obj_srv.as_str()) {
                return FullResp::new(404).header("Content-Length", "0");
            }
            let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
            let n = calls_srv.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                match case {
                    0 => {
                        let mut bad = body_srv.clone();
                        bad[0] ^= 0xFF;
                        FullResp::new(200)
                            .header("Content-Length", bad.len().to_string())
                            .header("x-amz-meta-kv-ns", ns_srv.clone())
                            .header("x-amz-meta-kv-key", kid_srv.clone())
                            .header("x-amz-meta-kv-parent", "-")
                            .header("x-amz-meta-kv-xxh3", xxh)
                            .body(bad)
                    }
                    1 => {
                        let bad = vec![0u8; body_srv.len() - 1];
                        FullResp::new(200)
                            .header("Content-Length", bad.len().to_string())
                            .header("x-amz-meta-kv-ns", ns_srv.clone())
                            .header("x-amz-meta-kv-key", kid_srv.clone())
                            .header("x-amz-meta-kv-parent", "-")
                            .header("x-amz-meta-kv-xxh3", xxh)
                            .body(bad)
                    }
                    _ => FullResp::new(200)
                        .header("Content-Length", body_srv.len().to_string())
                        .header("x-amz-meta-kv-ns", ns_srv.clone())
                        .header("x-amz-meta-kv-key", kid_srv.clone())
                        .header("x-amz-meta-kv-parent", "wrong-parent")
                        .header("x-amz-meta-kv-xxh3", xxh)
                        .body(body_srv.clone()),
                }
            } else {
                FullResp::new(200)
                    .header("Content-Length", body_srv.len().to_string())
                    .header("x-amz-meta-kv-ns", ns_srv.clone())
                    .header("x-amz-meta-kv-key", kid_srv.clone())
                    .header("x-amz-meta-kv-parent", "-")
                    .header("x-amz-meta-kv-xxh3", xxh)
                    .body(body_srv.clone())
            }
        })
        .await;
        inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
            vec![url],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
        let mut buf = vec![0u8; 8];
        let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
        *inner.slot_region.write().unwrap() = Some(region);
        let (kb, ko) = pack_keys(vec![k.clone()]);
        let (pb, po) = pack_keys(vec![Vec::new()]);
        Python::with_gil(|py| {
            let kbpy = PyBytes::new(py, &kb);
            let pbpy = PyBytes::new(py, &pb);
            engine
                .submit_prefetch("req-bad".into(), &kbpy, ko.clone(), &pbpy, po.clone())
                .unwrap();
        });
        assert!(wait_prefetch_absent(&inner, &k, Duration::from_secs(2)).await);
        // Give the task a moment to account its drop and ensure it stays
        // absent (no failure marking/ready promotion).
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(wait_prefetch_absent(&inner, &k, Duration::from_millis(50)).await);
        assert_eq!(inner.metrics.prefetch_drops.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.prefetch_hits.load(Ordering::Relaxed), 0);
        // Prefetch failure must not mark absent/cooldown/corrupt or poison
        // the breaker; a normal GET still fetches the valid body.
        {
            let now = mono_now_ms();
            let p = inner.presence.read().unwrap();
            assert!(!p.is_absent(&kid, now));
            assert!(!p.in_cooldown(&kid, now));
        }
        {
            let ctrl = inner.control.lock().unwrap();
            assert!(ctrl.report_buf.corrupt.is_empty());
            assert!(ctrl.report_buf.absent.is_empty());
        }
        let now_s = mono_now_ms() as f64 / 1000.0;
        assert_eq!(inner.breaker.lock().unwrap().window_counts(now_s).1, 0);
        let job = make_get_job(&inner, vec![k.clone()]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK], "case {case}");
        assert_eq!(comp.release_token, 0);
        assert_eq!(&buf[..8], &body[..], "case {case}");
        assert_eq!(seen.lock().unwrap().len(), 2, "case {case}");
        assert_eq!(inner.metrics.prefetch_hits.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.zero_copy_objects.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.bytes_get.load(Ordering::Relaxed), 8);
    }
}

#[test]
fn prefetch_cache_ttl_capacity_and_ns_rules() {
    let now = Instant::now();
    let mut c = PrefetchCache::new(8);
    // Expired entries are purged on query/insertion paths.
    c.entries.insert(
        b"old".to_vec(),
        PrefetchEntry {
            state: PrefetchState::InFlight,
            ns_id: "ns".into(),
            expires_at: now - Duration::from_secs(1),
            req_id: "r".into(),
            token: 99,
        },
    );
    assert_eq!(c.purge_expired(now), 1);
    assert!(c.entries.is_empty());
    // In-flight entries count against the row_bytes budget.
    c.insert_in_flight(b"a".to_vec(), "ns".into(), "r".into(), now, 1);
    assert_eq!(c.used_bytes(), 8);
    assert!(c.has_live_key(b"a", "ns", now));
    assert!(matches!(
        c.take_ready(b"a", "ns", now),
        PrefetchTake::InFlight
    ));
    // Wrong namespace is discarded.
    assert!(matches!(
        c.take_ready(b"a", "other", now),
        PrefetchTake::Discard
    ));
    assert!(c.entries.is_empty());
    // Wrong length Ready entry is discarded.
    c.entries.insert(
        b"b".to_vec(),
        PrefetchEntry {
            state: PrefetchState::Ready {
                data: Arc::new(vec![0u8; 7]),
            },
            ns_id: "ns".into(),
            expires_at: now + PREFETCH_TTL,
            req_id: "r".into(),
            token: 2,
        },
    );
    assert!(matches!(
        c.take_ready(b"b", "ns", now),
        PrefetchTake::Discard
    ));
    assert!(c.entries.is_empty());
    // Valid Ready entry is returned once and removed.
    c.entries.insert(
        b"c".to_vec(),
        PrefetchEntry {
            state: PrefetchState::Ready {
                data: Arc::new(vec![7u8; 8]),
            },
            ns_id: "ns".into(),
            expires_at: now + PREFETCH_TTL,
            req_id: "r".into(),
            token: 3,
        },
    );
    match c.take_ready(b"c", "ns", now) {
        PrefetchTake::Ready(d) => assert_eq!(*d, vec![7u8; 8]),
        _ => panic!("expected ready hit"),
    }
    assert!(c.entries.is_empty());

    // Entry-count cap evicts the earliest-expiring Ready entry.
    let mut cap = PrefetchCache::new(8);
    for i in 0..PREFETCH_MAX_ENTRIES {
        cap.entries.insert(
            format!("k{i:02}").into_bytes(),
            PrefetchEntry {
                state: PrefetchState::Ready {
                    data: Arc::new(vec![i as u8; 8]),
                },
                ns_id: "ns".into(),
                expires_at: now + Duration::from_millis(i as u64 + 1),
                req_id: "r".into(),
                token: i as u64,
            },
        );
    }
    assert_eq!(cap.entries.len(), PREFETCH_MAX_ENTRIES);
    assert!(cap.make_room(now));
    cap.insert_in_flight(b"new".to_vec(), "ns".into(), "r".into(), now, 1000);
    assert_eq!(cap.entries.len(), PREFETCH_MAX_ENTRIES);
    assert!(!cap.entries.contains_key(b"k00".as_slice()));
    assert!(cap.entries.contains_key(b"k63".as_slice()));
    assert!(cap.entries.contains_key(b"new".as_slice()));

    // Byte cap: in-flight reservations can make the next entry not fit;
    // in-flight entries are never evicted, so make_room skips instead.
    let big_row = PREFETCH_MAX_BYTES / 2 + 1;
    let mut big = PrefetchCache::new(big_row);
    assert!(big.make_room(now));
    big.insert_in_flight(b"x".to_vec(), "ns".into(), "r".into(), now, 1);
    assert_eq!(big.used_bytes(), big_row);
    assert!(!big.make_room(now));
    let mut too_big = PrefetchCache::new(PREFETCH_MAX_BYTES + 1);
    assert!(!too_big.make_room(now));
}

#[test]
fn prefetch_ffi_validation_clear_and_close_invalidation() {
    ensure_python();
    let engine = make_engine();
    let inner = engine.inner.clone();
    let k0 = offload_key(70);
    let k1 = offload_key(71);
    let (kb, ko) = pack_keys(vec![k0.clone(), k1.clone()]);
    let (pb, po) = pack_keys(vec![Vec::new(), k0.clone()]);
    Python::with_gil(|py| {
        let kbpy = PyBytes::new(py, &kb);
        let pbpy = PyBytes::new(py, &pb);
        // Valid layout accepted; without a runtime handle keys are dropped
        // safely instead of blocking/panicking.
        engine
            .submit_prefetch("r0".into(), &kbpy, ko.clone(), &pbpy, po.clone())
            .unwrap();
        assert_eq!(inner.metrics.prefetch_requests.load(Ordering::Relaxed), 2);
        assert_eq!(inner.metrics.prefetch_drops.load(Ordering::Relaxed), 2);
        // Fewer parents than keys pads empty parents.
        let empty_pb = PyBytes::new(py, b"");
        engine
            .submit_prefetch("r0b".into(), &kbpy, ko.clone(), &empty_pb, vec![0u32])
            .unwrap();
        // Invalid packed layouts -> PyValueError.
        let err = engine
            .submit_prefetch(
                "bad".into(),
                &kbpy,
                vec![1, kb.len() as u32],
                &pbpy,
                po.clone(),
            )
            .unwrap_err();
        assert!(err.is_instance_of::<pyo3::exceptions::PyValueError>(py));
        let err2 = engine
            .submit_prefetch("bad2".into(), &kbpy, vec![0], &pbpy, po.clone())
            .unwrap_err();
        assert!(err2.is_instance_of::<pyo3::exceptions::PyValueError>(py));
        let err3 = engine
            .submit_prefetch(
                "bad3".into(),
                &kbpy,
                ko.clone(),
                &pbpy,
                vec![1, pb.len() as u32],
            )
            .unwrap_err();
        assert!(err3.is_instance_of::<pyo3::exceptions::PyValueError>(py));
        let (pb2, po2) = pack_keys(vec![Vec::new(), k0.clone(), k1.clone()]);
        let pb2py = PyBytes::new(py, &pb2);
        let err4 = engine
            .submit_prefetch("bad4".into(), &kbpy, ko.clone(), &pb2py, po2)
            .unwrap_err();
        assert!(err4.is_instance_of::<pyo3::exceptions::PyValueError>(py));
    });
    // clear_prefetch only removes entries tagged with that req_id.
    {
        let mut c = inner.prefetch.lock().unwrap();
        let now = Instant::now();
        for (key, req) in [(&k0, "r1"), (&k1, "r2")] {
            c.entries.insert(
                key.clone(),
                PrefetchEntry {
                    state: PrefetchState::Ready {
                        data: Arc::new(vec![1u8; 8]),
                    },
                    ns_id: inner.current_ns_id(),
                    expires_at: now + PREFETCH_TTL,
                    req_id: req.into(),
                    token: 1,
                },
            );
        }
    }
    engine.clear_prefetch("r1".into());
    {
        let c = inner.prefetch.lock().unwrap();
        assert!(!c.entries.contains_key(&k0));
        assert!(c.entries.contains_key(&k1));
    }
    // Global invalidation (ns switch/drain/close helper) clears + bumps epoch.
    let epoch_before = inner.prefetch.lock().unwrap().epoch;
    inner.clear_prefetch_cache();
    {
        let c = inner.prefetch.lock().unwrap();
        assert!(c.entries.is_empty());
        assert_eq!(c.epoch, epoch_before + 1);
    }
}

#[test]
fn prefetch_cleared_on_close() {
    ensure_python();
    let engine = make_engine();
    let inner = engine.inner.clone();
    let k = offload_key(72);
    {
        let mut c = inner.prefetch.lock().unwrap();
        c.entries.insert(
            k.clone(),
            PrefetchEntry {
                state: PrefetchState::Ready {
                    data: Arc::new(vec![1u8; 8]),
                },
                ns_id: inner.current_ns_id(),
                expires_at: Instant::now() + PREFETCH_TTL,
                req_id: "r".into(),
                token: 1,
            },
        );
    }
    Python::with_gil(|py| engine.close(py));
    assert!(inner.closed.load(Ordering::Relaxed));
    assert!(inner.prefetch.lock().unwrap().entries.is_empty());
}

#[tokio::test]
async fn prefetch_wrong_ns_discard_and_inflight_clear() {
    ensure_python();
    // Wrong-namespace Ready entry is discarded and normal GET runs.
    let body = prefetch_test_body(73);
    let k = offload_key(73);
    let kid = key_id_string(&k).unwrap();
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    let ns_id = inner.current_ns_id();
    let obj_key = kvs3_common::key::object_key_from_offload(&ns_id, &k).unwrap();
    let body_srv = body.clone();
    let ns_srv = ns_id.clone();
    let kid_srv = kid.clone();
    let obj_srv = obj_key.clone();
    let (url, seen) = spawn_full_http_server(move |req| {
        if req.path.contains(obj_srv.as_str()) {
            let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
            FullResp::new(200)
                .header("Content-Length", body_srv.len().to_string())
                .header("x-amz-meta-kv-ns", ns_srv.clone())
                .header("x-amz-meta-kv-key", kid_srv.clone())
                .header("x-amz-meta-kv-parent", "-")
                .header("x-amz-meta-kv-xxh3", xxh)
                .body(body_srv.clone())
        } else {
            FullResp::new(404).header("Content-Length", "0")
        }
    })
    .await;
    inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
        vec![url],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    )));
    let mut buf = vec![0u8; 8];
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
    *inner.slot_region.write().unwrap() = Some(region);
    {
        let mut c = inner.prefetch.lock().unwrap();
        c.entries.insert(
            k.clone(),
            PrefetchEntry {
                state: PrefetchState::Ready {
                    data: Arc::new(vec![0xEEu8; 8]),
                },
                ns_id: "stale-ns".into(),
                expires_at: Instant::now() + PREFETCH_TTL,
                req_id: "stale".into(),
                token: 1,
            },
        );
    }
    let job = make_get_job(&inner, vec![k.clone()]);
    let comp = get::run_get_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(&buf[..8], &body[..]);
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert_eq!(inner.metrics.prefetch_hits.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.prefetch_drops.load(Ordering::Relaxed), 1);
    assert!(inner.prefetch.lock().unwrap().entries.is_empty());

    // clear_prefetch removes in-flight entries; late results are discarded.
    *inner.rt_handle.lock().unwrap() = Some(tokio::runtime::Handle::current());
    let body2 = prefetch_test_body(74);
    let k2 = offload_key(74);
    let kid2 = key_id_string(&k2).unwrap();
    let ns2 = inner.current_ns_id();
    let obj2 = kvs3_common::key::object_key_from_offload(&ns2, &k2).unwrap();
    let body2_srv = body2.clone();
    let ns2_srv = ns2.clone();
    let obj2_srv = obj2.clone();
    let (url2, _seen2) = spawn_full_http_server(move |req| {
        if req.path.contains(obj2_srv.as_str()) {
            let xxh = kvs3_common::xxh3::xxh3_hex(&body2_srv);
            FullResp::new(200)
                .header("Content-Length", body2_srv.len().to_string())
                .header("x-amz-meta-kv-ns", ns2_srv.clone())
                .header("x-amz-meta-kv-key", kid2.clone())
                .header("x-amz-meta-kv-parent", "-")
                .header("x-amz-meta-kv-xxh3", xxh)
                .body(body2_srv.clone())
                .delay(Duration::from_millis(20))
        } else {
            FullResp::new(404).header("Content-Length", "0")
        }
    })
    .await;
    inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
        vec![url2],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    )));
    let (kb, ko) = pack_keys(vec![k2.clone()]);
    let (pb, po) = pack_keys(vec![Vec::new()]);
    let drops_before = inner.metrics.prefetch_drops.load(Ordering::Relaxed);
    Python::with_gil(|py| {
        let kbpy = PyBytes::new(py, &kb);
        let pbpy = PyBytes::new(py, &pb);
        engine
            .submit_prefetch("req-clear".into(), &kbpy, ko.clone(), &pbpy, po.clone())
            .unwrap();
    });
    engine.clear_prefetch("req-clear".into());
    assert!(!inner.prefetch.lock().unwrap().entries.contains_key(&k2));
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(!inner.prefetch.lock().unwrap().entries.contains_key(&k2));
    assert!(inner.metrics.prefetch_drops.load(Ordering::Relaxed) > drops_before);
}

#[test]
fn rdma_adaptive_state_machine_threshold_cooldown_and_half_open() {
    let engine = make_engine_v(cfg_with_rdma_adaptive(2, 30_000, true));
    let inner = engine.inner.clone();
    inner.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::new()));
    assert!(!inner.rdma_degraded());
    assert!(inner.get_rdma_transport().is_some());
    assert!(inner.rdma_put_enabled());
    assert_eq!(inner.metrics.rdma_degraded.load(Ordering::Relaxed), 0);
    // One failure is below threshold=2; success resets the counter.
    inner.note_rdma_failure();
    assert!(!inner.rdma_degraded());
    inner.note_rdma_success();
    inner.note_rdma_failure();
    assert!(!inner.rdma_degraded());
    inner.note_rdma_failure();
    assert!(inner.rdma_degraded());
    assert!(inner.get_rdma_transport().is_none());
    assert!(!inner.rdma_put_enabled());
    assert_eq!(inner.metrics.rdma_degraded.load(Ordering::Relaxed), 1);
    assert_eq!(inner.stats_map().get("rdma_degraded"), Some(&1.0));
    // Failures during an active cooldown keep it degraded.
    inner.note_rdma_failure();
    assert!(inner.rdma_degraded());
    // Cooldown elapsed -> half-open probe is allowed.
    inner.rdma_degrade.lock().unwrap().degraded_until_ms = mono_now_ms().saturating_sub(1);
    assert!(!inner.rdma_degraded());
    assert!(inner.get_rdma_transport().is_some());
    assert!(inner.rdma_put_enabled());
    // Half-open probe failure re-enters cooldown.
    inner.note_rdma_failure();
    assert!(inner.rdma_degraded());
    assert!(inner.get_rdma_transport().is_none());
    assert_eq!(inner.metrics.rdma_degraded.load(Ordering::Relaxed), 1);
    // Half-open probe success clears degradation and resets failures.
    inner.rdma_degrade.lock().unwrap().degraded_until_ms = mono_now_ms().saturating_sub(1);
    assert!(!inner.rdma_degraded());
    inner.note_rdma_success();
    assert!(!inner.rdma_degraded());
    assert_eq!(inner.metrics.rdma_degraded.load(Ordering::Relaxed), 0);
    assert_eq!(inner.stats_map().get("rdma_degraded"), Some(&0.0));
    inner.note_rdma_failure();
    assert!(!inner.rdma_degraded());

    // adaptive_fallback=false and threshold=0 disable degradation entirely.
    for (adaptive, threshold) in [(false, 5u32), (true, 0u32)] {
        let eng = make_engine_v(cfg_with_rdma_adaptive(threshold, 1000, adaptive));
        let inn = eng.inner.clone();
        inn.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::new()));
        for _ in 0..20 {
            inn.note_rdma_failure();
        }
        assert!(!inn.rdma_degraded());
        assert!(inn.get_rdma_transport().is_some());
        assert!(inn.rdma_put_enabled());
        assert_eq!(inn.metrics.rdma_degraded.load(Ordering::Relaxed), 0);
    }
    // cooldown=0 allows immediate half-open retries after threshold.
    let eng0 = make_engine_v(cfg_with_rdma_adaptive(1, 0, true));
    let inn0 = eng0.inner.clone();
    inn0.note_rdma_failure();
    assert_eq!(inn0.metrics.rdma_degraded.load(Ordering::Relaxed), 1);
    assert!(!inn0.rdma_degraded());
    inn0.note_rdma_success();
    assert_eq!(inn0.metrics.rdma_degraded.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn rdma_get_adaptive_degrade_skips_rdma_and_half_open_recovers() {
    let body: Vec<u8> = (0..8).map(|i| 0x90u8 + i as u8).collect();
    let engine = make_engine_v(cfg_with_rdma_adaptive(2, 60_000, true));
    let inner = engine.inner.clone();
    let k = offload_key(80);
    let kid = key_id_string(&k).unwrap();
    let ns_id = inner.current_ns_id();
    let mode = Arc::new(AtomicUsize::new(0));
    let mode_srv = mode.clone();
    let body_srv = body.clone();
    let ns_srv = ns_id.clone();
    let kid_srv = kid.clone();
    let (url, seen) = spawn_full_http_server(move |req| {
        if req.headers.contains_key("x-rustfs-nixl-buffer") {
            if mode_srv.load(Ordering::SeqCst) == 1 {
                let buf_h = req.headers.get("x-rustfs-nixl-buffer").unwrap();
                let (addr, len) = parse_rdma_buffer(buf_h);
                assert_eq!(len, body_srv.len());
                unsafe {
                    std::ptr::copy_nonoverlapping(body_srv.as_ptr(), addr as *mut u8, len);
                }
                let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
                FullResp::new(200)
                    .header("Content-Length", "0")
                    .header("x-amz-rdma-reply", "200")
                    .header("x-amz-rdma-bytes-transferred", body_srv.len().to_string())
                    .header("x-amz-meta-kv-ns", ns_srv.clone())
                    .header("x-amz-meta-kv-key", kid_srv.clone())
                    .header("x-amz-meta-kv-parent", "-")
                    .header("x-amz-meta-kv-xxh3", xxh)
            } else {
                FullResp::new(200)
                    .header("Content-Length", "0")
                    .header("x-amz-rdma-reply", "501")
            }
        } else {
            let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
            FullResp::new(200)
                .header("Content-Length", body_srv.len().to_string())
                .header("x-amz-meta-kv-ns", ns_srv.clone())
                .header("x-amz-meta-kv-key", kid_srv.clone())
                .header("x-amz-meta-kv-parent", "-")
                .header("x-amz-meta-kv-xxh3", xxh)
                .body(body_srv.clone())
        }
    })
    .await;
    inner.ready.store(true, Ordering::SeqCst);
    inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
        vec![url],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    )));
    let mut buf = vec![0u8; 8];
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
    *inner.slot_region.write().unwrap() = Some(region);
    inner.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::new()));
    for _ in 0..2 {
        let job = make_get_job(&inner, vec![k.clone()]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
    }
    assert_eq!(inner.metrics.rdma_declines.load(Ordering::Relaxed), 2);
    assert_eq!(inner.metrics.rdma_fallbacks.load(Ordering::Relaxed), 2);
    assert!(inner.rdma_degraded());
    assert!(inner.get_rdma_transport().is_none());
    assert!(!inner.rdma_put_enabled());
    assert_eq!(inner.metrics.rdma_degraded.load(Ordering::Relaxed), 1);
    {
        let recs = seen.lock().unwrap();
        let rdma_reqs = recs
            .iter()
            .filter(|r| r.headers.contains_key("x-rustfs-nixl-buffer"))
            .count();
        assert_eq!(rdma_reqs, 2);
    }
    // Degraded GET skips RDMA headers entirely.
    let job = make_get_job(&inner, vec![k.clone()]);
    let comp = get::run_get_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    {
        let recs = seen.lock().unwrap();
        let rdma_reqs = recs
            .iter()
            .filter(|r| r.headers.contains_key("x-rustfs-nixl-buffer"))
            .count();
        assert_eq!(rdma_reqs, 2);
        assert_eq!(recs.len(), 5);
    }
    // Half-open probe succeeds over RDMA and clears degradation.
    inner.rdma_degrade.lock().unwrap().degraded_until_ms = mono_now_ms().saturating_sub(1);
    assert!(!inner.rdma_degraded());
    assert!(inner.get_rdma_transport().is_some());
    mode.store(1, Ordering::SeqCst);
    let job = make_get_job(&inner, vec![k.clone()]);
    let comp = get::run_get_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(&buf[..8], &body[..]);
    assert_eq!(inner.metrics.rdma_get_objects.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.rdma_degraded.load(Ordering::Relaxed), 0);
    assert!(!inner.rdma_degraded());
    assert!(inner.get_rdma_transport().is_some());
    {
        let recs = seen.lock().unwrap();
        let rdma_reqs = recs
            .iter()
            .filter(|r| r.headers.contains_key("x-rustfs-nixl-buffer"))
            .count();
        assert_eq!(rdma_reqs, 3);
    }
    assert_eq!(inner.stats_map().get("rdma_degraded"), Some(&0.0));
}

#[tokio::test]
async fn rdma_put_adaptive_degrade_skips_multipart_and_recovers_on_probe() {
    let pattern = put_pattern();
    let (url, seen, _parts) = spawn_mpu_s3(200, MockPart::Reply501, MockComplete::Ok).await;
    let mut cfg = base_cfg();
    cfg["rdma"] = json!({
        "mode": "rdma",
        "adaptive_fallback": true,
        "decline_threshold": 1,
        "fallback_cooldown_ms": 60_000,
        "transfer_timeout_ms": 1000,
        "release_margin_ms": 10
    });
    let mut buf = Vec::new();
    let (_engine, inner) = setup_put_engine(
        cfg,
        url,
        1,
        &mut buf,
        Some(Arc::new(crate::rdma::SimulatedRdmaTransport::new())),
    );
    buf.copy_from_slice(&pattern);
    attach_granted_kvcat(&inner, 1).await;
    assert!(inner.rdma_put_enabled());
    let job = make_put_job(&inner, vec![offload_key(90)]);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(comp.release_token, 0);
    assert_eq!(inner.metrics.rdma_put_declines.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.rdma_put_fallbacks.load(Ordering::Relaxed), 1);
    assert!(inner.rdma_degraded());
    assert!(!inner.rdma_put_enabled());
    assert_eq!(inner.metrics.rdma_degraded.load(Ordering::Relaxed), 1);
    let first_reqs = seen.lock().unwrap().len();
    assert_eq!(first_reqs, 4);
    assert!(seen
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.method == "POST" && r.path.contains("uploads=")));
    // Next PUT skips RDMA multipart entirely and uses one plain HTTP PUT.
    attach_granted_kvcat(&inner, 1).await;
    let job2 = make_put_job(&inner, vec![offload_key(91)]);
    let comp2 = put::run_put_job(inner.clone(), job2).await;
    assert_eq!(comp2.failures, vec![FAIL_OK]);
    {
        let recs = seen.lock().unwrap();
        assert_eq!(recs.len(), first_reqs + 1);
        let last = recs.last().unwrap();
        assert_eq!(last.method, "PUT");
        assert!(!last.path.contains('?'));
        assert!(!last.headers.contains_key("x-rustfs-nixl-buffer"));
    }
    assert_eq!(inner.metrics.rdma_put_declines.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.rdma_put_fallbacks.load(Ordering::Relaxed), 1);
    // Half-open probe against a healthy RDMA multipart server succeeds.
    inner.rdma_degrade.lock().unwrap().degraded_until_ms = mono_now_ms().saturating_sub(1);
    assert!(inner.rdma_put_enabled());
    let (happy_url, happy_seen, _) = spawn_mpu_s3(200, MockPart::RdmaOk, MockComplete::Ok).await;
    inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
        vec![happy_url],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    )));
    attach_granted_kvcat(&inner, 1).await;
    let job3 = make_put_job(&inner, vec![offload_key(92)]);
    let comp3 = put::run_put_job(inner.clone(), job3).await;
    assert_eq!(comp3.failures, vec![FAIL_OK]);
    assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.rdma_degraded.load(Ordering::Relaxed), 0);
    assert!(!inner.rdma_degraded());
    assert!(inner.rdma_put_enabled());
    assert!(happy_seen
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.method == "POST" && r.path.contains("uploads=")));
}

#[tokio::test]
async fn put_temp_durability_routes_http_to_temp_bucket_and_headers() {
    let pattern = put_pattern();
    let (s3_url, seen) = spawn_full_http_server(|req| {
        if req.method == "PUT" {
            FullResp::new(200)
        } else {
            FullResp::new(404).body(b"{}".to_vec())
        }
    })
    .await;
    let mut cfg = base_cfg();
    cfg["write_policy"]["durability"] = json!("temp");
    cfg["write_policy"]["durability_by_class"] = json!({"auto":"temp"});
    cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
    let mut buf = Vec::new();
    let (_engine, inner) = setup_put_engine(cfg, s3_url, 1, &mut buf, None);
    buf.copy_from_slice(&pattern);
    attach_granted_kvcat(&inner, 1).await;
    let keys = vec![offload_key(101)];
    let kid = key_id_string(&keys[0]).unwrap();
    let job = make_put_job(&inner, keys);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(comp.bytes, 8);
    assert_eq!(
        inner.metrics.write_durability_temp.load(Ordering::Relaxed),
        1
    );
    assert_eq!(inner.stats_map().get("write_durability_temp"), Some(&1.0));
    {
        let ctrl = inner.control.lock().unwrap();
        assert_eq!(ctrl.pending_publishes.len(), 1);
        assert_eq!(ctrl.pending_publishes.obj(0).unwrap().key, kid);
        assert_eq!(ctrl.pending_publishes.obj(0).unwrap().durability, "temp");
    }
    let recs = seen.lock().unwrap();
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0].method, "PUT");
    assert!(recs[0].path.starts_with("/kv-temp-bucket/"));
    assert!(recs[0].path.contains(&kid));
    assert_eq!(
        recs[0]
            .headers
            .get("x-amz-meta-kv-durability")
            .map(String::as_str),
        Some("temp")
    );
    assert_eq!(recs[0].body, pattern);
}

#[tokio::test]
async fn put_durable_default_stays_on_main_bucket_and_sends_header() {
    let pattern = put_pattern();
    let (s3_url, seen) = spawn_full_http_server(|req| {
        if req.method == "PUT" {
            FullResp::new(200)
        } else {
            FullResp::new(404).body(b"{}".to_vec())
        }
    })
    .await;
    let mut buf = Vec::new();
    let (_engine, inner) = setup_put_engine(base_cfg(), s3_url, 1, &mut buf, None);
    buf.copy_from_slice(&pattern);
    attach_granted_kvcat(&inner, 1).await;
    let job = make_put_job_classes(&inner, vec![offload_key(102)], &["shared"]);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    // CS-04 all-durable default: no temp class is configured by default.
    assert_eq!(
        inner.metrics.write_durability_temp.load(Ordering::Relaxed),
        0
    );
    assert_eq!(inner.stats_map().get("write_durability_temp"), Some(&0.0));
    assert_eq!(inner.metrics.put_durable_objects.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 0);
    {
        let ctrl = inner.control.lock().unwrap();
        assert_eq!(ctrl.pending_publishes.len(), 1);
        assert_eq!(ctrl.pending_publishes.obj(0).unwrap().durability, "durable");
    }
    let recs = seen.lock().unwrap();
    assert_eq!(recs.len(), 1);
    assert!(recs[0].path.starts_with("/kv-test-bucket/"));
    assert_eq!(
        recs[0]
            .headers
            .get("x-amz-meta-kv-durability")
            .map(String::as_str),
        Some("durable")
    );
}

#[tokio::test]
async fn rdma_put_temp_durability_uses_temp_bucket_for_all_multipart_calls() {
    let pattern = put_pattern();
    let (url, seen, parts) = spawn_mpu_s3(200, MockPart::RdmaOk, MockComplete::Ok).await;
    let mut cfg = cfg_with_rdma(1000, 100);
    cfg["write_policy"]["durability"] = json!("temp");
    cfg["write_policy"]["durability_by_class"] = json!({"auto":"temp","session":"temp"});
    cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
    let mut buf = Vec::new();
    let (_engine, inner) = setup_put_engine(
        cfg,
        url,
        1,
        &mut buf,
        Some(Arc::new(crate::rdma::SimulatedRdmaTransport::new())),
    );
    buf.copy_from_slice(&pattern);
    attach_granted_kvcat(&inner, 1).await;
    let keys = vec![offload_key(103)];
    let kid = key_id_string(&keys[0]).unwrap();
    let job = make_put_job(&inner, keys);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 1);
    assert_eq!(parts.lock().unwrap().len(), 1);
    {
        let ctrl = inner.control.lock().unwrap();
        assert_eq!(ctrl.pending_publishes.len(), 1);
        assert_eq!(ctrl.pending_publishes.obj(0).unwrap().key, kid);
        assert_eq!(ctrl.pending_publishes.obj(0).unwrap().durability, "temp");
    }
    let recs = seen.lock().unwrap();
    assert_eq!(recs.len(), 3);
    for rec in recs.iter() {
        assert!(
            rec.path.starts_with("/kv-temp-bucket/"),
            "path {}",
            rec.path
        );
    }
    assert_eq!(
        recs[0]
            .headers
            .get("x-amz-meta-kv-durability")
            .map(String::as_str),
        Some("temp")
    );
}

#[tokio::test]
async fn get_main_404_falls_back_to_temp_bucket_and_verifies_headers() {
    let body: Vec<u8> = (0..8).map(|i| 0x50u8 + i as u8).collect();
    let engine = make_engine_v({
        let mut cfg = base_cfg();
        cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
        cfg
    });
    let inner = engine.inner.clone();
    let k = offload_key(111);
    let kid = key_id_string(&k).unwrap();
    let ns_id = inner.current_ns_id();
    let body_srv = body.clone();
    let kid_srv = kid.clone();
    let ns_srv = ns_id.clone();
    let (url, seen) = spawn_full_http_server(move |req| {
        if req.path.starts_with("/kv-test-bucket/") {
            FullResp::new(404).body(b"<Error><Code>NoSuchKey</Code></Error>".to_vec())
        } else if req.path.starts_with("/kv-temp-bucket/") {
            let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
            FullResp::new(200)
                .header("x-amz-meta-kv-ns", ns_srv.clone())
                .header("x-amz-meta-kv-key", kid_srv.clone())
                .header("x-amz-meta-kv-parent", "-")
                .header("x-amz-meta-kv-xxh3", xxh)
                .body(body_srv.clone())
        } else {
            FullResp::new(500)
        }
    })
    .await;
    inner.ready.store(true, Ordering::SeqCst);
    inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
        vec![url],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    )));
    let mut buf = vec![0u8; 8];
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
    *inner.slot_region.write().unwrap() = Some(region);
    let job = make_get_job(&inner, vec![k]);
    let comp = get::run_get_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(comp.bytes, 8);
    assert_eq!(&buf[..8], &body[..]);
    let recs = seen.lock().unwrap();
    assert_eq!(recs.len(), 2);
    assert!(recs[0].path.starts_with("/kv-test-bucket/"));
    assert!(recs[1].path.starts_with("/kv-temp-bucket/"));
    assert_eq!(recs[0].method, "GET");
    assert_eq!(recs[1].method, "GET");
}

#[tokio::test]
async fn get_temp_fallback_404_is_not_found_and_nosuchbucket_not_retried() {
    // Both buckets return NoSuchKey -> FAIL_NOT_FOUND after two attempts.
    let engine = make_engine_v({
        let mut cfg = base_cfg();
        cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
        cfg
    });
    let inner = engine.inner.clone();
    let k = offload_key(112);
    let (url, seen) = spawn_full_http_server(|_req| {
        FullResp::new(404).body(b"<Error><Code>NoSuchKey</Code></Error>".to_vec())
    })
    .await;
    inner.ready.store(true, Ordering::SeqCst);
    inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
        vec![url],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    )));
    let mut buf = vec![0u8; 8];
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
    *inner.slot_region.write().unwrap() = Some(region);
    let job = make_get_job(&inner, vec![k]);
    let comp = get::run_get_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_NOT_FOUND]);
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert_eq!(inner.control.lock().unwrap().report_buf.absent.len(), 1);

    // NoSuchBucket on the main bucket is a config error and must not
    // fall back to the temp bucket.
    let engine2 = make_engine_v({
        let mut cfg = base_cfg();
        cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
        cfg
    });
    let inner2 = engine2.inner.clone();
    let k2 = offload_key(113);
    let (url2, seen2) = spawn_full_http_server(|_req| {
        FullResp::new(404).body(b"<Error><Code>NoSuchBucket</Code></Error>".to_vec())
    })
    .await;
    inner2.ready.store(true, Ordering::SeqCst);
    inner2.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
        vec![url2],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    )));
    let mut buf2 = vec![0u8; 8];
    let region2 = Arc::new(unsafe { SlotRegion::new(buf2.as_mut_ptr(), 1, 8) });
    *inner2.slot_region.write().unwrap() = Some(region2);
    let job2 = make_get_job(&inner2, vec![k2]);
    let comp2 = get::run_get_job(inner2.clone(), job2).await;
    assert_eq!(comp2.failures, vec![FAIL_CONFIG]);
    assert_eq!(seen2.lock().unwrap().len(), 1);
    assert_eq!(inner2.metrics.config_error_count(), 1);
}

#[tokio::test]
async fn get_temp_fallback_reuses_rdma_headers_and_declines_fall_back() {
    let body: Vec<u8> = (0..8).map(|i| 0x30u8 + i as u8).collect();
    let mut cfg = base_cfg();
    cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
    cfg["rdma"] = json!({"mode": "get", "adaptive_fallback": false});
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    let k = offload_key(114);
    let kid = key_id_string(&k).unwrap();
    let ns_id = inner.current_ns_id();
    let body_srv = body.clone();
    let kid_srv = kid.clone();
    let ns_srv = ns_id.clone();
    let (url, seen) = spawn_full_http_server(move |req| {
        if req.path.starts_with("/kv-test-bucket/") {
            FullResp::new(404).body(b"<Error><Code>NoSuchKey</Code></Error>".to_vec())
        } else {
            let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
            FullResp::new(200)
                .header("x-amz-meta-kv-ns", ns_srv.clone())
                .header("x-amz-meta-kv-key", kid_srv.clone())
                .header("x-amz-meta-kv-parent", "-")
                .header("x-amz-meta-kv-xxh3", xxh)
                .body(body_srv.clone())
        }
    })
    .await;
    inner.ready.store(true, Ordering::SeqCst);
    inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
        vec![url],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    )));
    let mut buf = vec![0u8; 8];
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
    *inner.slot_region.write().unwrap() = Some(region);
    inner.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::new()));
    let job = make_get_job(&inner, vec![k]);
    let comp = get::run_get_job(inner.clone(), job).await;
    // The server serves ordinary HTTP (RDMA fallback), which the existing
    // GET path accepts while counting the fallback.
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(&buf[..8], &body[..]);
    let recs = seen.lock().unwrap();
    assert_eq!(recs.len(), 2);
    for rec in recs.iter() {
        assert!(rec.headers.contains_key("x-rustfs-nixl-buffer"));
    }
    assert_eq!(inner.metrics.rdma_fallbacks.load(Ordering::Relaxed), 1);
}

fn set_segment_io(mut cfg: Value, chunks: usize, max_bytes: u64, gap: u32) -> Value {
    cfg["io"]["segment_max_chunks"] = json!(chunks);
    cfg["io"]["segment_max_bytes"] = json!(max_bytes);
    cfg["io"]["segment_gap_max_rows"] = json!(gap);
    cfg
}

fn test_segment_key(ns: &str, key: &[u8], n: u32) -> String {
    kvs3_common::key::segment_object_key(
        ns,
        &key[..32],
        1_700_000_000_000,
        "0123456789abcdef",
        "job-5",
        n,
    )
    .unwrap()
}

fn segmap_body(entries: Vec<Value>) -> String {
    json!({"entries": entries}).to_string()
}

fn seg_entry(key: &str, seg: &str, off: u32, xxh3: &str, mac: &str, durability: &str) -> Value {
    json!({
        "key": key,
        "seg": seg,
        "seg_off": off,
        "xxh3": xxh3,
        "mac": mac,
        "durability": durability,
    })
}

async fn attach_segmap_kvcat(
    inner: &Arc<EngineInner>,
    status: u16,
    body: String,
    delay_ms: u64,
) -> Arc<AtomicUsize> {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits2 = hits.clone();
    let body = Arc::new(body);
    let (url, _seen) = spawn_full_http_server(move |req| {
        if req.path.contains("/segmap") {
            hits2.fetch_add(1, Ordering::SeqCst);
            let mut resp = FullResp::new(status).body(body.as_bytes().to_vec());
            if delay_ms > 0 {
                resp = resp.delay(Duration::from_millis(delay_ms));
            }
            resp
        } else if req.path.contains("/claim") {
            FullResp::new(200).body(br#"{"results":["granted"]}"#.to_vec())
        } else {
            FullResp::new(404).body(b"{}".to_vec())
        }
    })
    .await;
    inner.control.lock().unwrap().kvcat = Some(Arc::new(KvcatClient::new(&url, None)));
    hits
}

#[derive(Clone, Copy)]
enum SegS3Mode {
    Range,
    IgnoreRange,
    Status(u16),
    DelayRange(Duration),
}

fn parse_test_range(v: &str) -> Option<(usize, usize)> {
    let rest = v.trim().strip_prefix("bytes=")?;
    let (a, b) = rest.split_once('-')?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

async fn spawn_seg_s3(mode: SegS3Mode, object: Vec<u8>) -> (String, Arc<Mutex<Vec<FullReq>>>) {
    let object = Arc::new(object);
    spawn_full_http_server(move |req| {
        if let SegS3Mode::Status(st) = mode {
            return FullResp::new(st);
        }
        let obj: &[u8] = object.as_ref();
        let delay = match mode {
            SegS3Mode::DelayRange(d) => Some(d),
            _ => None,
        };
        let mut resp = if matches!(mode, SegS3Mode::IgnoreRange) {
            FullResp::new(200).body(obj.to_vec())
        } else if let Some(rh) = req.headers.get("range") {
            match parse_test_range(rh) {
                Some((s, e)) if s <= e && e < obj.len() => FullResp::new(206)
                    .header("content-range", format!("bytes {s}-{e}/{}", obj.len()))
                    .body(obj[s..=e].to_vec()),
                _ => FullResp::new(416).header("content-range", format!("bytes */{}", obj.len())),
            }
        } else {
            FullResp::new(200).body(obj.to_vec())
        };
        if let Some(d) = delay {
            resp = resp.delay(d);
        }
        resp
    })
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_segment_get(
    cfg: Value,
    keys: Vec<Vec<u8>>,
    entries: Vec<Value>,
    object: Vec<u8>,
    mode: SegS3Mode,
    kv_status: u16,
    kv_delay_ms: u64,
    deadline_ms: Option<u64>,
) -> (
    Vec<u8>,
    Vec<FullReq>,
    Arc<EngineInner>,
    CompletionData,
    Arc<AtomicUsize>,
) {
    let n = keys.len();
    let (url, seen) = spawn_seg_s3(mode, object).await;
    let mut buf = Vec::new();
    let (_engine, inner) = setup_get_engine(cfg, url, n, &mut buf);
    let hits = attach_segmap_kvcat(&inner, kv_status, segmap_body(entries), kv_delay_ms).await;
    let mut job = make_get_job(&inner, keys);
    if let Some(ms) = deadline_ms {
        job.deadline = Instant::now() + Duration::from_millis(ms);
    }
    let comp = get::run_get_job(inner.clone(), job).await;
    let recs = seen.lock().unwrap().clone();
    (buf, recs, inner, comp, hits)
}

async fn spawn_seg_put_server(
    fail_seg_status: Option<u16>,
    seg_delay_ms: u64,
) -> (String, Arc<Mutex<Vec<FullReq>>>) {
    spawn_full_http_server(move |req| {
        if req.method != "PUT" {
            return FullResp::new(404).body(b"{}".to_vec());
        }
        if req.path.contains("/seg/") {
            if let Some(st) = fail_seg_status {
                return FullResp::new(st);
            }
            if seg_delay_ms > 0 {
                return FullResp::new(200).delay(Duration::from_millis(seg_delay_ms));
            }
        }
        FullResp::new(200)
    })
    .await
}

#[test]
fn put_segment_grouping_helper_boundaries() {
    let vals = vec![0usize, 1, 2, 3, 4];
    assert!(put::group_upload_indices(&[], 2, 100, 8).is_empty());
    assert_eq!(
        put::group_upload_indices(&vals, 2, 1000, 8),
        vec![vec![0, 1], vec![2, 3], vec![4]]
    );
    // max_bytes=16 with row_bytes=8 allows exactly 2 rows per group.
    assert_eq!(
        put::group_upload_indices(&vals, 8, 16, 8),
        vec![vec![0, 1], vec![2, 3], vec![4]]
    );
    // max_bytes=8 allows only single-row groups.
    assert_eq!(
        put::group_upload_indices(&vals, 8, 8, 8),
        vec![vec![0], vec![1], vec![2], vec![3], vec![4]]
    );
    assert_eq!(
        put::group_upload_indices(&[7, 2], 3, 16, 8),
        vec![vec![7, 2]]
    );
}

#[tokio::test]
async fn put_segment_merges_two_keys_single_put_and_publishes_offsets() {
    let row0: Vec<u8> = (0..8).map(|i| 0x10u8 + i).collect();
    let row1: Vec<u8> = (0..8).map(|i| 0x20u8 + i).collect();
    let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
    let (s3_url, seen) = spawn_seg_put_server(None, 0).await;
    let mut buf = Vec::new();
    let (_engine, inner) = setup_put_engine(cfg, s3_url, 2, &mut buf, None);
    buf[..8].copy_from_slice(&row0);
    buf[8..16].copy_from_slice(&row1);
    let mac_secret = b"seg-secret";
    {
        let mut c = inner.control.lock().unwrap();
        c.mac_key = Some(mac_secret.to_vec());
        c.mac_key_derived = Some(kvs3_common::xxh3::kv_mac_key_from_secret(mac_secret));
    }
    attach_granted_kvcat(&inner, 2).await;
    let keys = vec![offload_key(1), offload_key(2)];
    let kids: Vec<String> = keys.iter().map(|k| key_id_string(k).unwrap()).collect();
    let job = make_put_job_classes(&inner, keys, &["shared", "shared"]);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
    assert_eq!(comp.ok, vec![true, true]);
    assert_eq!(comp.bytes, 16);
    assert_eq!(comp.release_token, 0);
    // Slot contents are untouched by the packed PUT.
    assert_eq!(&buf[0..8], row0.as_slice());
    assert_eq!(&buf[8..16], row1.as_slice());
    let recs = seen.lock().unwrap().clone();
    assert_eq!(recs.len(), 1);
    let rec = &recs[0];
    assert_eq!(rec.method, "PUT");
    assert!(
        rec.path.starts_with("/kv-test-bucket/seg/ns-placeholder/"),
        "{}",
        rec.path
    );
    assert_eq!(
        rec.headers.get("x-amz-meta-kv-seg").map(String::as_str),
        Some("1")
    );
    assert_eq!(
        rec.headers.get("x-amz-meta-kv-ns").map(String::as_str),
        Some("ns-placeholder")
    );
    assert_eq!(
        rec.headers.get("x-amz-meta-kv-writer").map(String::as_str),
        Some("inst-1")
    );
    assert_eq!(
        rec.headers.get("x-amz-meta-kv-row").map(String::as_str),
        Some("8")
    );
    assert_eq!(
        rec.headers.get("x-amz-meta-kv-chunks").map(String::as_str),
        Some("2")
    );
    assert_eq!(
        rec.headers
            .get("x-amz-meta-kv-durability")
            .map(String::as_str),
        Some("durable")
    );
    let mut body = row0.clone();
    body.extend_from_slice(&row1);
    assert_eq!(rec.body, body);
    let ns_id = inner.current_ns_id();
    let derived = kvs3_common::xxh3::kv_mac_key_from_secret(mac_secret);
    let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
    let h1 = kvs3_common::xxh3::xxh3_hex(&row1);
    {
        let ctrl = inner.control.lock().unwrap();
        assert_eq!(ctrl.pending_publishes.len(), 2);
        let p0 = ctrl.pending_publishes.obj(0).unwrap();
        let p1 = ctrl.pending_publishes.obj(1).unwrap();
        assert_eq!(p0.key, kids[0]);
        assert_eq!(p1.key, kids[1]);
        assert_eq!(p0.seg, p1.seg);
        assert!(!p0.seg.is_empty());
        let parsed = kvs3_common::key::parse_segment_object_key(&p0.seg).unwrap();
        assert_eq!(parsed.ns, ns_id);
        assert_eq!(parsed.inst16.len(), 16);
        assert_eq!(p0.seg_off, 0);
        assert_eq!(p1.seg_off, 8);
        assert_eq!(p0.xxh3, h0);
        assert_eq!(p1.xxh3, h1);
        assert_eq!(p0.len, 8);
        assert_eq!(p0.durability, "durable");
        assert_eq!(
            p0.mac,
            kvs3_common::xxh3::kv_mac_hex_with_key(&derived, &ns_id, &kids[0], &h0)
        );
        assert_eq!(
            p1.mac,
            kvs3_common::xxh3::kv_mac_hex_with_key(&derived, &ns_id, &kids[1], &h1)
        );
    }
    assert_eq!(inner.metrics.put_seg_objects.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.put_seg_chunks.load(Ordering::Relaxed), 2);
    assert_eq!(inner.metrics.put_seg_fallbacks.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 16);
    assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 16);
    assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.put_durable_objects.load(Ordering::Relaxed), 2);
    assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 0);
    let stats = inner.stats_map();
    assert_eq!(stats.get("put_seg_objects"), Some(&1.0));
    assert_eq!(stats.get("put_seg_chunks"), Some(&2.0));
    assert_eq!(stats.get("put_seg_fallbacks"), Some(&0.0));
    assert_eq!(stats.get("put_physical_wa"), Some(&1.0));
}

#[tokio::test]
async fn put_segment_temp_durability_uses_temp_bucket() {
    let row0 = vec![0u8; 8];
    let row1 = vec![1u8; 8];
    let mut cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
    cfg["write_policy"]["durability"] = json!("temp");
    cfg["write_policy"]["durability_by_class"] = json!({"auto":"temp"});
    cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
    let (s3_url, seen) = spawn_seg_put_server(None, 0).await;
    let mut buf = Vec::new();
    let (_engine, inner) = setup_put_engine(cfg, s3_url, 2, &mut buf, None);
    buf[..8].copy_from_slice(&row0);
    buf[8..16].copy_from_slice(&row1);
    attach_granted_kvcat(&inner, 2).await;
    let job = make_put_job(&inner, vec![offload_key(31), offload_key(32)]);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
    let recs = seen.lock().unwrap().clone();
    assert_eq!(recs.len(), 1);
    assert!(
        recs[0]
            .path
            .starts_with("/kv-temp-bucket/seg/ns-placeholder/"),
        "{}",
        recs[0].path
    );
    assert_eq!(
        recs[0]
            .headers
            .get("x-amz-meta-kv-durability")
            .map(String::as_str),
        Some("temp")
    );
    let ctrl = inner.control.lock().unwrap();
    assert_eq!(ctrl.pending_publishes.len(), 2);
    for (_, p) in ctrl.pending_publishes.iter() {
        assert_eq!(p.durability, "temp");
        assert!(!p.seg.is_empty());
    }
}

#[tokio::test]
async fn put_segment_500_falls_back_to_per_key_puts() {
    let row0: Vec<u8> = (0..8).map(|i| 0x30u8 + i).collect();
    let row1: Vec<u8> = (0..8).map(|i| 0x40u8 + i).collect();
    let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
    let (s3_url, seen) = spawn_seg_put_server(Some(500), 0).await;
    let mut buf = Vec::new();
    let (_engine, inner) = setup_put_engine(cfg, s3_url, 2, &mut buf, None);
    buf[..8].copy_from_slice(&row0);
    buf[8..16].copy_from_slice(&row1);
    attach_granted_kvcat(&inner, 2).await;
    let keys = vec![offload_key(41), offload_key(42)];
    let kids: Vec<String> = keys.iter().map(|k| key_id_string(k).unwrap()).collect();
    let job = make_put_job(&inner, keys);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
    assert_eq!(comp.bytes, 16);
    let recs = seen.lock().unwrap().clone();
    assert_eq!(recs.len(), 4);
    let seg_calls: Vec<&FullReq> = recs
        .iter()
        .filter(|r| r.method == "PUT" && r.path.contains("/seg/"))
        .collect();
    assert_eq!(seg_calls.len(), 1);
    let legacy: Vec<&FullReq> = recs
        .iter()
        .filter(|r| r.method == "PUT" && !r.path.contains("/seg/"))
        .collect();
    assert_eq!(legacy.len(), 2);
    let delete_calls: Vec<&FullReq> = recs
        .iter()
        .filter(|r| r.method == "POST" && r.path.contains("delete="))
        .collect();
    assert_eq!(delete_calls.len(), 1);
    let delete_body = String::from_utf8_lossy(&delete_calls[0].body);
    assert!(delete_body.contains("<Key>seg/"), "{delete_body}");
    for (i, kid) in kids.iter().enumerate() {
        let rec = legacy.iter().find(|r| r.path.contains(kid)).unwrap();
        assert!(rec.path.starts_with("/kv-test-bucket/kv/"), "{}", rec.path);
        let expected = if i == 0 { &row0 } else { &row1 };
        assert_eq!(&rec.body, expected);
    }
    assert_eq!(inner.metrics.put_seg_fallbacks.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.put_seg_objects.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.put_seg_chunks.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 16);
    assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 3);
    assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 32);
    assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 16);
    assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 0);
    let stats = inner.stats_map();
    assert_eq!(stats.get("put_attempts"), Some(&3.0));
    assert_eq!(stats.get("put_attempt_bytes"), Some(&32.0));
    assert_eq!(stats.get("put_orphan_bytes"), Some(&16.0));
    assert_eq!(stats.get("put_physical_wa"), Some(&2.0));
    let ctrl = inner.control.lock().unwrap();
    assert_eq!(ctrl.pending_publishes.len(), 2);
    for (_, p) in ctrl.pending_publishes.iter() {
        assert!(p.seg.is_empty());
        assert_eq!(p.seg_off, 0);
        assert!(p.mac.is_empty());
    }
}

#[tokio::test]
async fn put_segment_timeout_falls_back_to_per_key_puts() {
    let mut cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
    cfg["io"]["put_timeout_ms"] = json!(100);
    let (s3_url, seen) = spawn_seg_put_server(None, 300).await;
    let mut buf = Vec::new();
    let (_engine, inner) = setup_put_engine(cfg, s3_url, 2, &mut buf, None);
    attach_granted_kvcat(&inner, 2).await;
    let job = make_put_job(&inner, vec![offload_key(51), offload_key(52)]);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
    assert_eq!(inner.metrics.put_seg_fallbacks.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.put_seg_objects.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 3);
    assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 32);
    assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 16);
    assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 16);
    assert_eq!(inner.stats_map().get("put_physical_wa"), Some(&2.0));
    let recs = seen.lock().unwrap().clone();
    assert_eq!(recs.len(), 4);
    assert_eq!(
        recs.iter()
            .filter(|r| r.method == "PUT" && r.path.contains("/seg/"))
            .count(),
        1
    );
    assert_eq!(
        recs.iter()
            .filter(|r| r.method == "POST" && r.path.contains("delete="))
            .count(),
        1
    );
}

#[tokio::test]
async fn put_segment_max_chunks_splits_three_keys_into_two_groups() {
    let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
    let (s3_url, seen) = spawn_seg_put_server(None, 0).await;
    let mut buf = Vec::new();
    let (_engine, inner) = setup_put_engine(cfg, s3_url, 3, &mut buf, None);
    for (i, b) in buf.iter_mut().enumerate() {
        *b = i as u8;
    }
    attach_granted_kvcat(&inner, 3).await;
    let keys = vec![offload_key(61), offload_key(62), offload_key(63)];
    let kids: Vec<String> = keys.iter().map(|k| key_id_string(k).unwrap()).collect();
    let job = make_put_job(&inner, keys);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK, FAIL_OK]);
    assert_eq!(comp.bytes, 24);
    let recs = seen.lock().unwrap().clone();
    assert_eq!(recs.len(), 2);
    let seg_rec = recs.iter().find(|r| r.path.contains("/seg/")).unwrap();
    assert_eq!(
        seg_rec
            .headers
            .get("x-amz-meta-kv-chunks")
            .map(String::as_str),
        Some("2")
    );
    assert_eq!(seg_rec.body.len(), 16);
    let legacy_rec = recs.iter().find(|r| !r.path.contains("/seg/")).unwrap();
    assert!(legacy_rec.path.contains(&kids[2]), "{}", legacy_rec.path);
    assert_eq!(legacy_rec.body.len(), 8);
    assert_eq!(inner.metrics.put_seg_objects.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.put_seg_chunks.load(Ordering::Relaxed), 2);
    let ctrl = inner.control.lock().unwrap();
    assert_eq!(ctrl.pending_publishes.len(), 3);
    assert!(!ctrl.pending_publishes.obj(0).unwrap().seg.is_empty());
    assert!(!ctrl.pending_publishes.obj(1).unwrap().seg.is_empty());
    assert!(ctrl.pending_publishes.obj(2).unwrap().seg.is_empty());
}

#[tokio::test]
async fn put_segment_disabled_for_single_row_modes_and_rdma() {
    let mut cases: Vec<(Value, usize)> = Vec::new();
    cases.push((set_segment_io(base_cfg(), 0, 268_435_456, 4), 2));
    cases.push((set_segment_io(base_cfg(), 1, 268_435_456, 4), 2));
    cases.push((set_segment_io(base_cfg(), 2, 268_435_456, 4), 1));
    for mode in ["get", "rdma"] {
        let mut c = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        c["rdma"] = json!({"mode": mode});
        cases.push((c, 2));
    }
    for (cfg, n_keys) in cases {
        let (s3_url, seen) = spawn_seg_put_server(None, 0).await;
        let mut buf = Vec::new();
        let (_engine, inner) = setup_put_engine(cfg, s3_url, n_keys, &mut buf, None);
        attach_granted_kvcat(&inner, n_keys).await;
        let keys: Vec<Vec<u8>> = (0..n_keys).map(|i| offload_key(70 + i as u8)).collect();
        let job = make_put_job(&inner, keys);
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK; n_keys]);
        let recs = seen.lock().unwrap().clone();
        assert_eq!(recs.len(), n_keys);
        for r in recs {
            assert!(r.path.starts_with("/kv-test-bucket/kv/"), "{}", r.path);
            assert!(!r.path.contains("/seg/"), "{}", r.path);
        }
        assert_eq!(inner.metrics.put_seg_objects.load(Ordering::Relaxed), 0);
        assert_eq!(inner.metrics.put_seg_fallbacks.load(Ordering::Relaxed), 0);
    }
}

#[tokio::test]
async fn get_segment_contiguous_two_keys_single_range_request() {
    let ns_id = "ns-placeholder";
    let k1 = offload_key(101);
    let k2 = offload_key(102);
    let kid1 = key_id_string(&k1).unwrap();
    let kid2 = key_id_string(&k2).unwrap();
    let seg = test_segment_key(ns_id, &k1, 0);
    let row0: Vec<u8> = (0..8).map(|i| 0x50u8 + i).collect();
    let row1: Vec<u8> = (0..8).map(|i| 0x60u8 + i).collect();
    let mut object = row0.clone();
    object.extend_from_slice(&row1);
    let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
    let h1 = kvs3_common::xxh3::xxh3_hex(&row1);
    let entries = vec![
        seg_entry(&kid1, &seg, 0, &h0, "", ""),
        seg_entry(&kid2, &seg, 8, &h1, "", ""),
    ];
    let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
    let (buf, recs, inner, comp, _hits) = run_segment_get(
        cfg,
        vec![k1, k2],
        entries,
        object,
        SegS3Mode::Range,
        200,
        0,
        None,
    )
    .await;
    assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
    assert_eq!(comp.ok, vec![true, true]);
    assert_eq!(comp.bytes, 16);
    assert_eq!(comp.release_token, 0);
    assert_eq!(&buf[0..8], row0.as_slice());
    assert_eq!(&buf[8..16], row1.as_slice());
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0].method, "GET");
    assert!(
        recs[0]
            .path
            .starts_with("/kv-test-bucket/seg/ns-placeholder/"),
        "{}",
        recs[0].path
    );
    assert_eq!(
        recs[0].headers.get("range").map(String::as_str),
        Some("bytes=0-15")
    );
    assert!(!recs[0].headers.contains_key("x-rustfs-nixl-buffer"));
    assert_eq!(inner.metrics.get_seg_requests.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.get_seg_chunks.load(Ordering::Relaxed), 2);
    assert_eq!(
        inner.metrics.get_seg_range_ignored.load(Ordering::Relaxed),
        0
    );
    assert_eq!(inner.metrics.get_seg_map_fail.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.zero_copy_objects.load(Ordering::Relaxed), 2);
    assert_eq!(inner.metrics.zero_copy_bytes.load(Ordering::Relaxed), 16);
    assert_eq!(inner.metrics.bytes_get.load(Ordering::Relaxed), 16);
    {
        let b = inner.budget.lock().unwrap();
        assert_eq!(b.inflight_read_bytes, 0);
        assert_eq!(b.window_bytes(), 16.0);
    }
    {
        let c = inner.control.lock().unwrap();
        assert_eq!(c.report_buf.access.len(), 2);
    }
    let stats = inner.stats_map();
    assert_eq!(stats.get("get_seg_requests"), Some(&1.0));
    assert_eq!(stats.get("get_seg_chunks"), Some(&2.0));
    assert_eq!(stats.get("get_seg_range_ignored"), Some(&0.0));
    assert_eq!(stats.get("get_seg_map_fail"), Some(&0.0));
}

#[tokio::test]
async fn get_segment_gap_merge_split_and_zero_gap() {
    let ns_id = "ns-placeholder";
    // gap = 2 rows <= 4: one request covering bytes=0-31.
    {
        let k1 = offload_key(111);
        let k2 = offload_key(112);
        let kid1 = key_id_string(&k1).unwrap();
        let kid2 = key_id_string(&k2).unwrap();
        let seg = test_segment_key(ns_id, &k1, 0);
        let mut object = vec![0u8; 32];
        let row0: Vec<u8> = (0..8).map(|i| 0x11u8 + i).collect();
        let row1: Vec<u8> = (0..8).map(|i| 0x21u8 + i).collect();
        object[..8].copy_from_slice(&row0);
        object[24..32].copy_from_slice(&row1);
        let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
        let h1 = kvs3_common::xxh3::xxh3_hex(&row1);
        let entries = vec![
            seg_entry(&kid1, &seg, 0, &h0, "", ""),
            seg_entry(&kid2, &seg, 24, &h1, "", ""),
        ];
        let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        let (buf, recs, _inner, comp, _) = run_segment_get(
            cfg,
            vec![k1, k2],
            entries,
            object,
            SegS3Mode::Range,
            200,
            0,
            None,
        )
        .await;
        assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
        assert_eq!(recs.len(), 1);
        assert_eq!(
            recs[0].headers.get("range").map(String::as_str),
            Some("bytes=0-31")
        );
        assert_eq!(&buf[0..8], row0.as_slice());
        assert_eq!(&buf[8..16], row1.as_slice());
    }
    // gap = 5 rows > default 4: two separate requests.
    {
        let k1 = offload_key(113);
        let k2 = offload_key(114);
        let kid1 = key_id_string(&k1).unwrap();
        let kid2 = key_id_string(&k2).unwrap();
        let seg = test_segment_key(ns_id, &k1, 0);
        let mut object = vec![0u8; 56];
        let row0: Vec<u8> = (0..8).map(|i| 0x31u8 + i).collect();
        let row1: Vec<u8> = (0..8).map(|i| 0x41u8 + i).collect();
        object[..8].copy_from_slice(&row0);
        object[48..56].copy_from_slice(&row1);
        let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
        let h1 = kvs3_common::xxh3::xxh3_hex(&row1);
        let entries = vec![
            seg_entry(&kid1, &seg, 0, &h0, "", ""),
            seg_entry(&kid2, &seg, 48, &h1, "", ""),
        ];
        let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        let (buf, recs, _inner, comp, _) = run_segment_get(
            cfg,
            vec![k1, k2],
            entries,
            object,
            SegS3Mode::Range,
            200,
            0,
            None,
        )
        .await;
        assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
        assert_eq!(recs.len(), 2);
        let ranges: std::collections::HashSet<String> = recs
            .iter()
            .filter_map(|r| r.headers.get("range").cloned())
            .collect();
        assert!(ranges.contains("bytes=0-7"), "{ranges:?}");
        assert!(ranges.contains("bytes=48-55"), "{ranges:?}");
        assert_eq!(&buf[0..8], row0.as_slice());
        assert_eq!(&buf[8..16], row1.as_slice());
    }
    // segment_gap_max_rows = 0: even a 1-row gap is split.
    {
        let k1 = offload_key(115);
        let k2 = offload_key(116);
        let kid1 = key_id_string(&k1).unwrap();
        let kid2 = key_id_string(&k2).unwrap();
        let seg = test_segment_key(ns_id, &k1, 0);
        let mut object = vec![0u8; 24];
        let row0: Vec<u8> = (0..8).map(|i| 0x51u8 + i).collect();
        let row1: Vec<u8> = (0..8).map(|i| 0x61u8 + i).collect();
        object[..8].copy_from_slice(&row0);
        object[16..24].copy_from_slice(&row1);
        let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
        let h1 = kvs3_common::xxh3::xxh3_hex(&row1);
        let entries = vec![
            seg_entry(&kid1, &seg, 0, &h0, "", ""),
            seg_entry(&kid2, &seg, 16, &h1, "", ""),
        ];
        let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 0);
        let (buf, recs, _inner, comp, _) = run_segment_get(
            cfg,
            vec![k1, k2],
            entries,
            object,
            SegS3Mode::Range,
            200,
            0,
            None,
        )
        .await;
        assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
        assert_eq!(recs.len(), 2);
        let ranges: std::collections::HashSet<String> = recs
            .iter()
            .filter_map(|r| r.headers.get("range").cloned())
            .collect();
        assert!(ranges.contains("bytes=0-7"), "{ranges:?}");
        assert!(ranges.contains("bytes=16-23"), "{ranges:?}");
        assert_eq!(&buf[0..8], row0.as_slice());
        assert_eq!(&buf[8..16], row1.as_slice());
    }
}

#[tokio::test]
async fn get_segment_range_ignored_200_fallback_counts() {
    let ns_id = "ns-placeholder";
    let k1 = offload_key(121);
    let k2 = offload_key(122);
    let kid1 = key_id_string(&k1).unwrap();
    let kid2 = key_id_string(&k2).unwrap();
    let seg = test_segment_key(ns_id, &k1, 0);
    let row0: Vec<u8> = (0..8).map(|i| 0x71u8 + i).collect();
    let row1: Vec<u8> = (0..8).map(|i| 0x81u8 + i).collect();
    let mut object = row0.clone();
    object.extend_from_slice(&row1);
    let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
    let h1 = kvs3_common::xxh3::xxh3_hex(&row1);
    let entries = vec![
        seg_entry(&kid1, &seg, 0, &h0, "", ""),
        seg_entry(&kid2, &seg, 8, &h1, "", ""),
    ];
    let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
    let (buf, _recs, inner, comp, _) = run_segment_get(
        cfg,
        vec![k1, k2],
        entries,
        object.clone(),
        SegS3Mode::IgnoreRange,
        200,
        0,
        None,
    )
    .await;
    assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
    assert_eq!(&buf[0..8], row0.as_slice());
    assert_eq!(&buf[8..16], row1.as_slice());
    assert_eq!(
        inner.metrics.get_seg_range_ignored.load(Ordering::Relaxed),
        1
    );
    assert_eq!(inner.metrics.get_seg_requests.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn get_segment_416_500_and_timeout_are_transient_without_absent() {
    let ns_id = "ns-placeholder";
    let k1 = offload_key(131);
    let k2 = offload_key(132);
    let kid1 = key_id_string(&k1).unwrap();
    let kid2 = key_id_string(&k2).unwrap();
    let seg = test_segment_key(ns_id, &k1, 0);
    let row0 = vec![1u8; 8];
    let row1 = vec![2u8; 8];
    let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
    let h1 = kvs3_common::xxh3::xxh3_hex(&row1);
    let entries = vec![
        seg_entry(&kid1, &seg, 0, &h0, "", ""),
        seg_entry(&kid2, &seg, 8, &h1, "", ""),
    ];
    let mut object = row0.clone();
    object.extend_from_slice(&row1);
    let cases = [
        SegS3Mode::Status(416),
        SegS3Mode::Status(500),
        SegS3Mode::DelayRange(Duration::from_millis(300)),
    ];
    for mode in cases {
        let mut cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        cfg["io"]["get_timeout_ms"] = json!(100);
        let (_buf, _recs, inner, comp, _) = run_segment_get(
            cfg,
            vec![k1.clone(), k2.clone()],
            entries.clone(),
            object.clone(),
            mode,
            200,
            0,
            None,
        )
        .await;
        assert_eq!(comp.failures, vec![FAIL_TRANSIENT, FAIL_TRANSIENT]);
        assert_eq!(comp.ok, vec![false, false]);
        assert_eq!(comp.bytes, 0);
        assert_eq!(comp.release_token, 0);
        assert_eq!(
            inner.presence.read().unwrap().absent_count(mono_now_ms()),
            0
        );
        assert_eq!(inner.presence.read().unwrap().cooldown_count(), 0);
        assert_eq!(inner.metrics.get_seg_requests.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.get_seg_chunks.load(Ordering::Relaxed), 2);
        let now_s = mono_now_ms() as f64 / 1000.0;
        assert!(inner.breaker.lock().unwrap().window_counts(now_s).1 >= 1);
        let b = inner.budget.lock().unwrap();
        assert_eq!(b.inflight_read_bytes, 0);
        assert_eq!(b.window_bytes(), 0.0);
    }
}

#[tokio::test]
async fn get_segment_404_marks_absent_not_found() {
    let ns_id = "ns-placeholder";
    let k1 = offload_key(141);
    let kid1 = key_id_string(&k1).unwrap();
    let seg = test_segment_key(ns_id, &k1, 0);
    let row0 = vec![3u8; 8];
    let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
    let entries = vec![seg_entry(&kid1, &seg, 0, &h0, "", "")];
    let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
    let (_buf, _recs, inner, comp, _) = run_segment_get(
        cfg,
        vec![k1],
        entries,
        row0,
        SegS3Mode::Status(404),
        200,
        0,
        None,
    )
    .await;
    assert_eq!(comp.failures, vec![FAIL_NOT_FOUND]);
    assert_eq!(
        inner.presence.read().unwrap().absent_count(mono_now_ms()),
        1
    );
}

#[tokio::test]
async fn get_segment_partial_row_xxh3_and_mac_verify() {
    let ns_id = "ns-placeholder";
    let mac_secret = b"get-seg-secret";
    let derived = kvs3_common::xxh3::kv_mac_key_from_secret(mac_secret);
    // Row 0 corrupt xxh3, row 1 good with valid MAC.
    {
        let k1 = offload_key(151);
        let k2 = offload_key(152);
        let kid1 = key_id_string(&k1).unwrap();
        let kid2 = key_id_string(&k2).unwrap();
        let seg = test_segment_key(ns_id, &k1, 0);
        let row0: Vec<u8> = (0..8).map(|i| 0x91u8 + i).collect();
        let row1: Vec<u8> = (0..8).map(|i| 0xA1u8 + i).collect();
        let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
        let h1 = kvs3_common::xxh3::xxh3_hex(&row1);
        let mac1 = kvs3_common::xxh3::kv_mac_hex_with_key(&derived, ns_id, &kid2, &h1);
        let mut object = row0.clone();
        object.extend_from_slice(&row1);
        // Corrupt row0 in the response body while metadata keeps h0.
        object[0] ^= 0xff;
        let entries = vec![
            seg_entry(&kid1, &seg, 0, &h0, "", ""),
            seg_entry(&kid2, &seg, 8, &h1, &mac1, ""),
        ];
        let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        let (url, _seen) = spawn_seg_s3(SegS3Mode::Range, object.clone()).await;
        let mut buf = Vec::new();
        let (_engine, inner) = setup_get_engine(cfg, url, 2, &mut buf);
        {
            let mut c = inner.control.lock().unwrap();
            c.mac_key = Some(mac_secret.to_vec());
            c.mac_key_derived = Some(derived);
        }
        let hits = attach_segmap_kvcat(&inner, 200, segmap_body(entries), 0).await;
        let job = make_get_job(&inner, vec![k1, k2]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_CORRUPT, FAIL_OK]);
        assert_eq!(comp.ok, vec![false, true]);
        assert_eq!(comp.bytes, 8);
        assert_eq!(
            inner.presence.read().unwrap().absent_count(mono_now_ms()),
            1
        );
        assert_eq!(inner.metrics.verify_fail_count("seg_xxh3"), 1);
        assert_eq!(inner.metrics.verify_fail_count("seg_mac"), 0);
        assert_eq!(inner.metrics.zero_copy_objects.load(Ordering::Relaxed), 1);
        assert_eq!(&buf[8..16], row1.as_slice());
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }
    // Row 0 bad MAC, row 1 good MAC (both xxh3 correct).
    {
        let k1 = offload_key(153);
        let k2 = offload_key(154);
        let kid1 = key_id_string(&k1).unwrap();
        let kid2 = key_id_string(&k2).unwrap();
        let seg = test_segment_key(ns_id, &k1, 0);
        let row0: Vec<u8> = (0..8).map(|i| 0xB1u8 + i).collect();
        let row1: Vec<u8> = (0..8).map(|i| 0xC1u8 + i).collect();
        let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
        let h1 = kvs3_common::xxh3::xxh3_hex(&row1);
        let mac0 = "deadbeef".to_string();
        let mac1 = kvs3_common::xxh3::kv_mac_hex_with_key(&derived, ns_id, &kid2, &h1);
        let mut object = row0.clone();
        object.extend_from_slice(&row1);
        let entries = vec![
            seg_entry(&kid1, &seg, 0, &h0, &mac0, ""),
            seg_entry(&kid2, &seg, 8, &h1, &mac1, ""),
        ];
        let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        let (url, _seen) = spawn_seg_s3(SegS3Mode::Range, object).await;
        let mut buf = Vec::new();
        let (_engine, inner) = setup_get_engine(cfg, url, 2, &mut buf);
        {
            let mut c = inner.control.lock().unwrap();
            c.mac_key = Some(mac_secret.to_vec());
            c.mac_key_derived = Some(derived);
        }
        attach_segmap_kvcat(&inner, 200, segmap_body(entries), 0).await;
        let job = make_get_job(&inner, vec![k1.clone(), k2]);
        let comp = get::run_get_job(inner.clone(), job).await;
        // C026: MAC failure fails closed locally (FAIL_LOCAL), cools the key
        // and does not mark absent/corrupt storm.
        assert_eq!(comp.failures, vec![FAIL_LOCAL, FAIL_OK]);
        assert_eq!(inner.metrics.verify_fail_count("seg_mac"), 1);
        assert_eq!(
            inner.presence.read().unwrap().absent_count(mono_now_ms()),
            0
        );
        assert!(inner
            .presence
            .read()
            .unwrap()
            .in_cooldown_raw(&k1, mono_now_ms()));
        assert_eq!(&buf[8..16], row1.as_slice());
        assert_eq!(&buf[0..8], &[0u8; 8]);
    }
    // Empty row.mac with mac_key configured must fail closed, not bypass.
    {
        let k3 = offload_key(155);
        let kid3 = key_id_string(&k3).unwrap();
        let seg = test_segment_key(ns_id, &k3, 0);
        let row3: Vec<u8> = (0..8).map(|i| 0xD1u8 + i).collect();
        let h3 = kvs3_common::xxh3::xxh3_hex(&row3);
        let entries = vec![seg_entry(&kid3, &seg, 0, &h3, "", "")];
        let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        let (url, _seen) = spawn_seg_s3(SegS3Mode::Range, row3.clone()).await;
        let mut buf = Vec::new();
        let (_engine, inner) = setup_get_engine(cfg, url, 1, &mut buf);
        {
            let mut c = inner.control.lock().unwrap();
            c.mac_key = Some(mac_secret.to_vec());
            c.mac_key_derived = Some(derived);
        }
        attach_segmap_kvcat(&inner, 200, segmap_body(entries), 0).await;
        let job = make_get_job(&inner, vec![k3.clone()]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_LOCAL]);
        assert_eq!(comp.ok, vec![false]);
        assert_eq!(inner.metrics.verify_fail_count("seg_mac"), 1);
        assert_eq!(
            inner.presence.read().unwrap().absent_count(mono_now_ms()),
            0
        );
        assert!(inner
            .presence
            .read()
            .unwrap()
            .in_cooldown_raw(&k3, mono_now_ms()));
        assert_eq!(&buf[0..8], &[0u8; 8]);
    }
    // Segment placement outside seg/{ns}/ must fail closed locally.
    {
        let k4 = offload_key(156);
        let kid4 = key_id_string(&k4).unwrap();
        let row4 = vec![0xE1u8; 8];
        let h4 = kvs3_common::xxh3::xxh3_hex(&row4);
        let entries = vec![seg_entry(
            &kid4,
            "seg/other-ns/aa/bb/1-inst-job-0.seg",
            0,
            &h4,
            "",
            "",
        )];
        let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        let (url, _seen) = spawn_seg_s3(SegS3Mode::Range, row4).await;
        let mut buf = Vec::new();
        let (_engine, inner) = setup_get_engine(cfg, url, 1, &mut buf);
        attach_segmap_kvcat(&inner, 200, segmap_body(entries), 0).await;
        let job = make_get_job(&inner, vec![k4]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_LOCAL]);
        assert_eq!(inner.metrics.verify_fail_count("seg_ns"), 1);
    }
}

#[tokio::test]
async fn get_segment_temp_durability_uses_temp_bucket() {
    let ns_id = "ns-placeholder";
    let k1 = offload_key(161);
    let kid1 = key_id_string(&k1).unwrap();
    let seg = test_segment_key(ns_id, &k1, 0);
    let row0 = vec![0x55u8; 8];
    let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
    let entries = vec![seg_entry(&kid1, &seg, 0, &h0, "", "temp")];
    let mut cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
    cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
    let (buf, recs, _inner, comp, _) = run_segment_get(
        cfg,
        vec![k1],
        entries,
        row0.clone(),
        SegS3Mode::Range,
        200,
        0,
        None,
    )
    .await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(&buf[0..8], row0.as_slice());
    assert_eq!(recs.len(), 1);
    assert!(
        recs[0]
            .path
            .starts_with("/kv-temp-bucket/seg/ns-placeholder/"),
        "{}",
        recs[0].path
    );
}

#[tokio::test]
async fn get_segment_segmap_empty_and_legacy_entries_use_legacy_get() {
    let ns_id = "ns-placeholder";
    let k1 = offload_key(171);
    let kid1 = key_id_string(&k1).unwrap();
    let row0: Vec<u8> = (0..8).map(|i| 0xD1u8 + i).collect();
    let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
    // Empty segmap response means legacy fetch_one handles the key.
    let body0 = Vec::new();
    let body_seg_empty = vec![json!({"key":kid1,"seg":"","seg_off":0})];
    for entries_case in [body0, body_seg_empty] {
        let (s3_url, seen) = spawn_full_http_server({
            let ns_srv = ns_id.to_string();
            let kid_srv = kid1.clone();
            let row_srv = row0.clone();
            let h_srv = h0.clone();
            move |req| {
                if req.method == "GET" {
                    FullResp::new(200)
                        .header("x-amz-meta-kv-ns", ns_srv.clone())
                        .header("x-amz-meta-kv-key", kid_srv.clone())
                        .header("x-amz-meta-kv-parent", "-")
                        .header("x-amz-meta-kv-xxh3", h_srv.clone())
                        .body(row_srv.clone())
                } else {
                    FullResp::new(404).body(b"{}".to_vec())
                }
            }
        })
        .await;
        let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
        let mut buf = Vec::new();
        let (_engine, inner) = setup_get_engine(cfg, s3_url, 1, &mut buf);
        let hits = attach_segmap_kvcat(&inner, 200, segmap_body(entries_case), 0).await;
        let job = make_get_job(&inner, vec![k1.clone()]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(&buf[0..8], row0.as_slice());
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(inner.metrics.get_seg_requests.load(Ordering::Relaxed), 0);
        let recs = seen.lock().unwrap().clone();
        assert_eq!(recs.len(), 1);
        assert!(
            recs[0].path.starts_with("/kv-test-bucket/kv/"),
            "{}",
            recs[0].path
        );
        assert!(!recs[0].headers.contains_key("range"));
    }
}

#[tokio::test]
async fn get_segment_segmap_failure_and_timeout_fail_job_without_s3() {
    let ns_id = "ns-placeholder";
    let k1 = offload_key(181);
    let kid1 = key_id_string(&k1).unwrap();
    let seg = test_segment_key(ns_id, &k1, 0);
    let row0 = vec![0x77u8; 8];
    let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
    let entries = vec![seg_entry(&kid1, &seg, 0, &h0, "", "")];
    let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
    // kvcat HTTP 500 -> whole job FAIL_TRANSIENT, no S3 request.
    let (_buf, recs, inner, comp, hits) = run_segment_get(
        cfg.clone(),
        vec![k1.clone()],
        entries.clone(),
        row0.clone(),
        SegS3Mode::Range,
        500,
        0,
        None,
    )
    .await;
    assert_eq!(comp.failures, vec![FAIL_TRANSIENT]);
    assert_eq!(comp.ok, vec![false]);
    assert_eq!(comp.bytes, 0);
    assert_eq!(comp.release_token, 0);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(inner.metrics.get_seg_map_fail.load(Ordering::Relaxed), 1);
    assert!(recs.is_empty(), "no S3 GET on segmap failure");
    assert_eq!(
        inner.presence.read().unwrap().absent_count(mono_now_ms()),
        0
    );
    // Slow segmap past job deadline -> segmap fail transient.
    let (_buf2, recs2, inner2, comp2, hits2) = run_segment_get(
        cfg,
        vec![k1],
        entries,
        row0,
        SegS3Mode::Range,
        200,
        400,
        Some(100),
    )
    .await;
    assert_eq!(comp2.failures, vec![FAIL_TRANSIENT]);
    assert_eq!(hits2.load(Ordering::SeqCst), 1);
    assert_eq!(inner2.metrics.get_seg_map_fail.load(Ordering::Relaxed), 1);
    assert!(recs2.is_empty());
}

#[tokio::test]
async fn get_segment_disabled_and_rdma_mode_skip_segmap() {
    let ns_id = "ns-placeholder";
    let k1 = offload_key(191);
    let kid1 = key_id_string(&k1).unwrap();
    let row0: Vec<u8> = (0..8).map(|i| 0xE1u8 + i).collect();
    let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
    let cases: Vec<(Value, bool)> = vec![
        (set_segment_io(base_cfg(), 0, 268_435_456, 4), false),
        (set_segment_io(base_cfg(), 1, 268_435_456, 4), false),
        (
            {
                let mut c = set_segment_io(base_cfg(), 2, 268_435_456, 4);
                c["rdma"] = json!({"mode": "get"});
                c
            },
            true,
        ),
    ];
    for (cfg, with_rdma) in cases {
        let (s3_url, seen) = spawn_full_http_server({
            let ns_srv = ns_id.to_string();
            let kid_srv = kid1.clone();
            let row_srv = row0.clone();
            let h_srv = h0.clone();
            move |req| {
                if req.method == "GET" {
                    FullResp::new(200)
                        .header("x-amz-meta-kv-ns", ns_srv.clone())
                        .header("x-amz-meta-kv-key", kid_srv.clone())
                        .header("x-amz-meta-kv-parent", "-")
                        .header("x-amz-meta-kv-xxh3", h_srv.clone())
                        .body(row_srv.clone())
                } else {
                    FullResp::new(404).body(b"{}".to_vec())
                }
            }
        })
        .await;
        let mut buf = Vec::new();
        let (_engine, inner) = setup_get_engine(cfg, s3_url, 1, &mut buf);
        let hits = attach_segmap_kvcat(&inner, 500, "{}".to_string(), 0).await;
        let job = make_get_job(&inner, vec![k1.clone()]);
        let comp = get::run_get_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(hits.load(Ordering::SeqCst), 0, "segmap must not be called");
        assert_eq!(inner.metrics.get_seg_map_fail.load(Ordering::Relaxed), 0);
        assert_eq!(&buf[0..8], row0.as_slice());
        let recs = seen.lock().unwrap().clone();
        assert_eq!(recs.len(), 1);
        assert!(
            recs[0].path.starts_with("/kv-test-bucket/kv/"),
            "{}",
            recs[0].path
        );
        assert!(!recs[0].headers.contains_key("range"));
        if with_rdma {
            assert!(recs[0].headers.contains_key("x-rustfs-nixl-buffer"));
        }
    }
}

#[tokio::test]
async fn get_segment_fail_fast_stops_later_tasks() {
    let ns_id = "ns-placeholder";
    let k1 = offload_key(201);
    let k2 = offload_key(202);
    let k3 = offload_key(203);
    let kid1 = key_id_string(&k1).unwrap();
    let kid2 = key_id_string(&k2).unwrap();
    let seg = test_segment_key(ns_id, &k1, 0);
    let row0 = vec![0x12u8; 8];
    let row1 = vec![0x34u8; 8];
    let h0 = kvs3_common::xxh3::xxh3_hex(&row0);
    let h1 = kvs3_common::xxh3::xxh3_hex(&row1);
    let mut object = row0.clone();
    object.extend_from_slice(&row1);
    let entries = vec![
        seg_entry(&kid1, &seg, 0, &h0, "", ""),
        seg_entry(&kid2, &seg, 8, &h1, "", ""),
    ];
    let mut cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
    cfg["io"]["max_inflight_reads"] = json!(1);
    let (s3_url, seen) = spawn_seg_s3(SegS3Mode::Status(500), object).await;
    let mut buf = Vec::new();
    let (_engine, inner) = setup_get_engine(cfg, s3_url, 3, &mut buf);
    attach_segmap_kvcat(&inner, 200, segmap_body(entries), 0).await;
    let job = make_get_job(&inner, vec![k1, k2, k3]);
    let comp = get::run_get_job(inner.clone(), job).await;
    assert_eq!(
        comp.failures,
        vec![FAIL_TRANSIENT, FAIL_TRANSIENT, FAIL_CANCELLED]
    );
    let recs = seen.lock().unwrap().clone();
    assert_eq!(recs.len(), 1, "later legacy task must not be dispatched");
    assert!(recs[0].path.contains("/seg/"), "{}", recs[0].path);
    let _ = ns_id;
}

#[tokio::test]
async fn write_durability_temp_gauge_reflects_map_and_fallback() {
    let engine = make_engine();
    assert_eq!(
        engine
            .inner
            .metrics
            .write_durability_temp
            .load(Ordering::Relaxed),
        0
    );
    assert_eq!(
        engine.inner.stats_map().get("write_durability_temp"),
        Some(&0.0)
    );
    let mut cfg_empty = base_cfg();
    cfg_empty["write_policy"]["durability_by_class"] = json!({});
    let engine_empty = make_engine_v(cfg_empty);
    assert_eq!(
        engine_empty
            .inner
            .metrics
            .write_durability_temp
            .load(Ordering::Relaxed),
        0
    );
    let mut cfg_temp = base_cfg();
    cfg_temp["write_policy"]["durability"] = json!("temp");
    cfg_temp["write_policy"]["durability_by_class"] = json!({});
    let engine_temp = make_engine_v(cfg_temp);
    assert_eq!(
        engine_temp
            .inner
            .metrics
            .write_durability_temp
            .load(Ordering::Relaxed),
        1
    );
}

#[tokio::test]
async fn put_durability_by_class_routes_http_buckets_headers_and_counts() {
    let (s3_url, seen) = spawn_full_http_server(|req| {
        if req.method == "PUT" {
            FullResp::new(200)
        } else {
            FullResp::new(404).body(b"{}".to_vec())
        }
    })
    .await;
    let mut cfg = base_cfg();
    cfg["write_policy"]["durability_by_class"] =
        json!({"auto":"temp","session":"temp","shared":"durable"});
    cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
    let mut buf = Vec::new();
    let (_engine, inner) = setup_put_engine(cfg, s3_url, 3, &mut buf, None);
    for (i, b) in buf.iter_mut().enumerate() {
        *b = i as u8;
    }
    attach_granted_kvcat(&inner, 3).await;
    let keys = vec![offload_key(111), offload_key(112), offload_key(113)];
    let kids: Vec<String> = keys.iter().map(|k| key_id_string(k).unwrap()).collect();
    let job = make_put_job_classes(&inner, keys, &["auto", "session", "shared"]);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK, FAIL_OK]);
    assert_eq!(comp.bytes, 24);
    {
        let recs = seen.lock().unwrap();
        assert_eq!(recs.len(), 3);
        for (i, kid) in kids.iter().enumerate() {
            let rec = recs.iter().find(|r| r.path.contains(kid)).unwrap();
            let expected_dur = if i == 2 { "durable" } else { "temp" };
            let expected_bucket = if i == 2 {
                "/kv-test-bucket/"
            } else {
                "/kv-temp-bucket/"
            };
            assert!(rec.path.starts_with(expected_bucket), "{}", rec.path);
            assert_eq!(
                rec.headers
                    .get("x-amz-meta-kv-durability")
                    .map(String::as_str),
                Some(expected_dur)
            );
        }
    }
    {
        let ctrl = inner.control.lock().unwrap();
        assert_eq!(ctrl.pending_publishes.len(), 3);
        for (_, p) in ctrl.pending_publishes.iter() {
            if p.key == kids[2] {
                assert_eq!(p.durability, "durable");
            } else {
                assert_eq!(p.durability, "temp");
            }
        }
    }
    assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 2);
    assert_eq!(inner.metrics.put_durable_objects.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 3);
    assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 24);
    assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 24);

    // Without temp_bucket, temp keys stay in the main bucket but keep
    // temp headers/ObjMeta and counts.
    let (s3_url2, seen2) = spawn_full_http_server(|req| {
        if req.method == "PUT" {
            FullResp::new(200)
        } else {
            FullResp::new(404).body(b"{}".to_vec())
        }
    })
    .await;
    let mut buf2 = Vec::new();
    let mut cfg2 = base_cfg();
    cfg2["write_policy"]["durability_by_class"] = json!({"auto":"temp","shared":"durable"});
    let (_engine2, inner2) = setup_put_engine(cfg2, s3_url2, 2, &mut buf2, None);
    attach_granted_kvcat(&inner2, 2).await;
    let keys2 = vec![offload_key(114), offload_key(115)];
    let kid2: Vec<String> = keys2.iter().map(|k| key_id_string(k).unwrap()).collect();
    let job2 = make_put_job_classes(&inner2, keys2, &["auto", "shared"]);
    let comp2 = put::run_put_job(inner2.clone(), job2).await;
    assert_eq!(comp2.failures, vec![FAIL_OK, FAIL_OK]);
    {
        let recs = seen2.lock().unwrap();
        assert_eq!(recs.len(), 2);
        for rec in recs.iter() {
            assert!(rec.path.starts_with("/kv-test-bucket/"), "{}", rec.path);
        }
        let auto_rec = recs.iter().find(|r| r.path.contains(&kid2[0])).unwrap();
        let shared_rec = recs.iter().find(|r| r.path.contains(&kid2[1])).unwrap();
        assert_eq!(
            auto_rec
                .headers
                .get("x-amz-meta-kv-durability")
                .map(String::as_str),
            Some("temp")
        );
        assert_eq!(
            shared_rec
                .headers
                .get("x-amz-meta-kv-durability")
                .map(String::as_str),
            Some("durable")
        );
    }
    assert_eq!(inner2.metrics.put_temp_objects.load(Ordering::Relaxed), 1);
    assert_eq!(
        inner2.metrics.put_durable_objects.load(Ordering::Relaxed),
        1
    );

    // Unknown/empty classes fall back to write_policy.durability.
    let (s3_url3, seen3) = spawn_full_http_server(|req| {
        if req.method == "PUT" {
            FullResp::new(200)
        } else {
            FullResp::new(404).body(b"{}".to_vec())
        }
    })
    .await;
    let mut cfg3 = base_cfg();
    cfg3["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
    let mut buf3 = Vec::new();
    let (_engine3, inner3) = setup_put_engine(cfg3, s3_url3, 4, &mut buf3, None);
    attach_granted_kvcat(&inner3, 4).await;
    let keys3 = vec![
        offload_key(116),
        offload_key(117),
        offload_key(118),
        offload_key(119),
    ];
    let kid3: Vec<String> = keys3.iter().map(|k| key_id_string(k).unwrap()).collect();
    let job3 = make_put_job_classes(&inner3, keys3, &["unknown", "", "shared", "auto"]);
    let comp3 = put::run_put_job(inner3.clone(), job3).await;
    assert_eq!(comp3.failures, vec![FAIL_OK, FAIL_OK, FAIL_OK, FAIL_OK]);
    {
        let recs = seen3.lock().unwrap();
        assert_eq!(recs.len(), 4);
        for (i, kid) in kid3.iter().enumerate() {
            let rec = recs.iter().find(|r| r.path.contains(kid)).unwrap();
            assert!(rec.path.starts_with("/kv-test-bucket/"), "{}", rec.path);
            assert_eq!(
                rec.headers
                    .get("x-amz-meta-kv-durability")
                    .map(String::as_str),
                Some("durable")
            );
            let _ = i;
        }
    }
    assert_eq!(inner3.metrics.put_temp_objects.load(Ordering::Relaxed), 0);
    assert_eq!(
        inner3.metrics.put_durable_objects.load(Ordering::Relaxed),
        4
    );

    // Explicit empty map disables class routing; fallback durability=temp
    // applies to every class.
    let (s3_url4, seen4) = spawn_full_http_server(|req| {
        if req.method == "PUT" {
            FullResp::new(200)
        } else {
            FullResp::new(404).body(b"{}".to_vec())
        }
    })
    .await;
    let mut cfg4 = base_cfg();
    cfg4["write_policy"]["durability"] = json!("temp");
    cfg4["write_policy"]["durability_by_class"] = json!({});
    cfg4["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
    let mut buf4 = Vec::new();
    let (_engine4, inner4) = setup_put_engine(cfg4, s3_url4, 2, &mut buf4, None);
    attach_granted_kvcat(&inner4, 2).await;
    let job4 = make_put_job_classes(
        &inner4,
        vec![offload_key(120), offload_key(121)],
        &["shared", "auto"],
    );
    let comp4 = put::run_put_job(inner4.clone(), job4).await;
    assert_eq!(comp4.failures, vec![FAIL_OK, FAIL_OK]);
    {
        let recs = seen4.lock().unwrap();
        assert_eq!(recs.len(), 2);
        for rec in recs.iter() {
            assert!(rec.path.starts_with("/kv-temp-bucket/"), "{}", rec.path);
            assert_eq!(
                rec.headers
                    .get("x-amz-meta-kv-durability")
                    .map(String::as_str),
                Some("temp")
            );
        }
    }
    assert_eq!(inner4.metrics.put_temp_objects.load(Ordering::Relaxed), 2);
    assert_eq!(
        inner4.metrics.put_durable_objects.load(Ordering::Relaxed),
        0
    );
}

#[tokio::test]
async fn put_http_503_retry_counts_attempts_bytes_and_wa() {
    let pattern = put_pattern();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_srv = calls.clone();
    let (s3_url, seen) = spawn_full_http_server(move |req| {
        if req.method == "PUT" {
            let n = calls_srv.fetch_add(1, Ordering::SeqCst);
            if n < 2 {
                FullResp::new(503)
            } else {
                FullResp::new(200)
            }
        } else {
            FullResp::new(404).body(b"{}".to_vec())
        }
    })
    .await;
    let mut buf = Vec::new();
    let (_engine, inner) = setup_put_engine(base_cfg(), s3_url, 1, &mut buf, None);
    buf.copy_from_slice(&pattern);
    attach_granted_kvcat(&inner, 1).await;
    let job = make_put_job_classes(&inner, vec![offload_key(122)], &["shared"]);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(seen.lock().unwrap().len(), 3);
    assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 3);
    assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 24);
    assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 8);
    assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.put_durable_objects.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 0);
    assert_eq!(inner.stats_map().get("put_physical_wa"), Some(&3.0));
}

#[tokio::test]
async fn put_segment_groups_break_on_durability_change() {
    let cfg = set_segment_io(base_cfg(), 8, 268_435_456, 4);
    let mut cfg = cfg;
    cfg["write_policy"]["durability_by_class"] = json!({"auto":"temp","shared":"durable"});
    cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
    let (s3_url, seen) = spawn_seg_put_server(None, 0).await;
    let mut buf = Vec::new();
    let (_engine, inner) = setup_put_engine(cfg, s3_url, 4, &mut buf, None);
    for (i, b) in buf.iter_mut().enumerate() {
        *b = i as u8;
    }
    attach_granted_kvcat(&inner, 4).await;
    let keys = vec![
        offload_key(123),
        offload_key(124),
        offload_key(125),
        offload_key(126),
    ];
    let job = make_put_job_classes(&inner, keys, &["shared", "shared", "auto", "auto"]);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK; 4]);
    assert_eq!(comp.bytes, 32);
    {
        let recs = seen.lock().unwrap();
        assert_eq!(recs.len(), 2);
        let mut main_seg = 0;
        let mut temp_seg = 0;
        for r in recs.iter() {
            assert_eq!(r.method, "PUT");
            assert!(r.path.contains("/seg/"), "{}", r.path);
            if r.path.starts_with("/kv-test-bucket/") {
                main_seg += 1;
                assert_eq!(
                    r.headers
                        .get("x-amz-meta-kv-durability")
                        .map(String::as_str),
                    Some("durable")
                );
                assert_eq!(
                    r.headers.get("x-amz-meta-kv-chunks").map(String::as_str),
                    Some("2")
                );
            } else {
                assert!(r.path.starts_with("/kv-temp-bucket/"), "{}", r.path);
                temp_seg += 1;
                assert_eq!(
                    r.headers
                        .get("x-amz-meta-kv-durability")
                        .map(String::as_str),
                    Some("temp")
                );
                assert_eq!(
                    r.headers.get("x-amz-meta-kv-chunks").map(String::as_str),
                    Some("2")
                );
            }
        }
        assert_eq!(main_seg, 1);
        assert_eq!(temp_seg, 1);
    }
    {
        let ctrl = inner.control.lock().unwrap();
        assert_eq!(ctrl.pending_publishes.len(), 4);
        let segs: std::collections::HashSet<String> = ctrl
            .pending_publishes
            .iter()
            .map(|(_, p)| p.seg.clone())
            .collect();
        assert_eq!(segs.len(), 2);
        for (_, p) in ctrl.pending_publishes.iter() {
            if p.class == "shared" {
                assert_eq!(p.durability, "durable");
            } else {
                assert_eq!(p.durability, "temp");
            }
        }
    }
    assert_eq!(inner.metrics.put_seg_objects.load(Ordering::Relaxed), 2);
    assert_eq!(inner.metrics.put_seg_chunks.load(Ordering::Relaxed), 4);
    assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 2);
    assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 32);
    assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 32);
    assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 2);
    assert_eq!(inner.metrics.put_durable_objects.load(Ordering::Relaxed), 2);
    assert_eq!(inner.stats_map().get("put_physical_wa"), Some(&1.0));
    // Direct helper check: durability changes split contiguous runs before
    // max_chunks/size grouping.
    let vals = vec![0usize, 1, 2, 3, 4];
    let durs: Vec<String> = ["temp", "durable", "durable", "temp", "temp"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(
        put::group_upload_indices_by_durability(&vals, 8, 1000, 8, &durs),
        vec![vec![0], vec![1, 2], vec![3, 4]]
    );
}

#[tokio::test]
async fn rdma_put_durability_by_class_routes_to_temp_bucket_and_counts() {
    let pattern = put_pattern();
    let (url, seen, _parts) = spawn_mpu_s3(200, MockPart::RdmaOk, MockComplete::Ok).await;
    let mut cfg = cfg_with_rdma(1000, 100);
    cfg["write_policy"]["durability_by_class"] = json!({"session":"temp","shared":"durable"});
    cfg["write_policy"]["temp_bucket"] = json!("kv-temp-bucket");
    let mut buf = Vec::new();
    let (_engine, inner) = setup_put_engine(
        cfg,
        url,
        1,
        &mut buf,
        Some(Arc::new(crate::rdma::SimulatedRdmaTransport::new())),
    );
    buf.copy_from_slice(&pattern);
    attach_granted_kvcat(&inner, 1).await;
    let keys = vec![offload_key(127)];
    let kid = key_id_string(&keys[0]).unwrap();
    let job = make_put_job_classes(&inner, keys, &["session"]);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(inner.metrics.rdma_put_objects.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 8);
    assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 8);
    assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.put_durable_objects.load(Ordering::Relaxed), 0);
    assert_eq!(inner.stats_map().get("put_physical_wa"), Some(&1.0));
    {
        let ctrl = inner.control.lock().unwrap();
        assert_eq!(ctrl.pending_publishes.len(), 1);
        assert_eq!(ctrl.pending_publishes.obj(0).unwrap().key, kid);
        assert_eq!(ctrl.pending_publishes.obj(0).unwrap().durability, "temp");
    }
    let recs = seen.lock().unwrap();
    assert_eq!(recs.len(), 3);
    for rec in recs.iter() {
        assert!(rec.path.starts_with("/kv-temp-bucket/"), "{}", rec.path);
    }
}

#[tokio::test]
async fn advisory_claim_failure_with_segment_discard_counts_orphan_and_deletes_segment() {
    let (kv_url, _kv_seen) = spawn_http_server(|req| {
        if req.path.ends_with("/claim") {
            (500, b"{}".to_vec())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let (s3_url, seen) = spawn_full_http_server(|req| {
        if req.method == "PUT" {
            FullResp::new(200)
        } else if req.method == "POST" && req.path.contains("delete=") {
            FullResp::new(200).body(b"<DeleteResult></DeleteResult>".to_vec())
        } else {
            FullResp::new(404).body(b"{}".to_vec())
        }
    })
    .await;
    let mut cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
    cfg["write_policy"]["claim_mode"] = json!("advisory");
    let (_engine, inner, _buf) = put_test_engine(cfg, Some(&kv_url), &s3_url, 2);
    let comp = tokio::time::timeout(
        Duration::from_secs(2),
        put::run_put_job(
            inner.clone(),
            make_put_job(&inner, vec![offload_key(128), offload_key(129)]),
        ),
    )
    .await
    .unwrap();
    assert_eq!(comp.failures, vec![FAIL_SKIPPED, FAIL_SKIPPED]);
    assert_eq!(comp.bytes, 0);
    assert!(inner.control.lock().unwrap().pending_publishes.is_empty());
    assert_eq!(inner.metrics.put_seg_objects.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.put_seg_chunks.load(Ordering::Relaxed), 2);
    assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 16);
    assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 16);
    assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 16);
    assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 0);
    let recs = seen.lock().unwrap();
    let deletes: Vec<&FullReq> = recs
        .iter()
        .filter(|r| r.method == "POST" && r.path.contains("delete="))
        .collect();
    assert_eq!(deletes.len(), 1);
    let body = String::from_utf8_lossy(&deletes[0].body);
    assert!(body.contains("<Key>seg/"), "{body}");
}

#[tokio::test]
async fn advisory_discard_cleans_unshared_segment_but_keeps_shared_segment() {
    // Two 2-key segments: keys [0,1] granted (retained), keys [2,3] busy
    // (discarded) -> only the discarded segment is deleted.
    let (kv_url, _kv_seen) = spawn_http_server(|req| {
        if req.path.ends_with("/claim") {
            (
                200,
                br#"{"results":["granted","granted","busy","busy"]}"#.to_vec(),
            )
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let (s3_url, seen) = spawn_full_http_server(|req| {
        if req.method == "PUT" {
            FullResp::new(200)
        } else if req.method == "POST" && req.path.contains("delete=") {
            FullResp::new(200).body(b"<DeleteResult></DeleteResult>".to_vec())
        } else {
            FullResp::new(404).body(b"{}".to_vec())
        }
    })
    .await;
    let mut cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
    cfg["write_policy"]["claim_mode"] = json!("advisory");
    let (_engine, inner, _buf) = put_test_engine(cfg, Some(&kv_url), &s3_url, 4);
    let keys = vec![
        offload_key(130),
        offload_key(131),
        offload_key(132),
        offload_key(133),
    ];
    let comp = tokio::time::timeout(
        Duration::from_secs(2),
        put::run_put_job(inner.clone(), make_put_job(&inner, keys)),
    )
    .await
    .unwrap();
    assert_eq!(
        comp.failures,
        vec![FAIL_OK, FAIL_OK, FAIL_SKIPPED, FAIL_SKIPPED]
    );
    assert_eq!(comp.bytes, 16);
    assert_eq!(inner.metrics.put_seg_objects.load(Ordering::Relaxed), 2);
    assert_eq!(inner.metrics.put_seg_chunks.load(Ordering::Relaxed), 4);
    assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 2);
    assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 32);
    assert_eq!(inner.metrics.bytes_put.load(Ordering::Relaxed), 32);
    assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 16);
    assert_eq!(inner.metrics.put_temp_objects.load(Ordering::Relaxed), 0);
    let kept_segs: std::collections::HashSet<String> = {
        let ctrl = inner.control.lock().unwrap();
        assert_eq!(ctrl.pending_publishes.len(), 2);
        ctrl.pending_publishes
            .iter()
            .map(|(_, p)| p.seg.clone())
            .collect()
    };
    assert_eq!(kept_segs.len(), 1);
    let kept_seg = kept_segs.into_iter().next().unwrap();
    {
        let recs = seen.lock().unwrap();
        let put_segs: Vec<String> = recs
            .iter()
            .filter(|r| r.method == "PUT" && r.path.contains("/seg/"))
            .map(|r| r.path.trim_start_matches("/kv-test-bucket/").to_string())
            .collect();
        assert_eq!(put_segs.len(), 2);
        let discarded_seg = put_segs
            .iter()
            .find(|s| **s != kept_seg)
            .expect("discarded segment")
            .clone();
        let deletes: Vec<&FullReq> = recs
            .iter()
            .filter(|r| r.method == "POST" && r.path.contains("delete="))
            .collect();
        assert_eq!(deletes.len(), 1);
        let body = String::from_utf8_lossy(&deletes[0].body);
        assert!(body.contains(&discarded_seg), "{body}");
        assert!(!body.contains(&kept_seg), "{body}");
    }

    // Shared segment: two keys in one segment, one granted and one busy;
    // the retained key keeps the segment alive and no delete is issued.
    let (kv_url2, _kv_seen2) = spawn_http_server(|req| {
        if req.path.ends_with("/claim") {
            (200, br#"{"results":["granted","busy"]}"#.to_vec())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let (s3_url2, seen2) = spawn_full_http_server(|req| {
        if req.method == "PUT" {
            FullResp::new(200)
        } else if req.method == "POST" && req.path.contains("delete=") {
            FullResp::new(200).body(b"<DeleteResult></DeleteResult>".to_vec())
        } else {
            FullResp::new(404).body(b"{}".to_vec())
        }
    })
    .await;
    let mut cfg2 = set_segment_io(base_cfg(), 4, 268_435_456, 4);
    cfg2["write_policy"]["claim_mode"] = json!("advisory");
    let (_engine2, inner2, _buf2) = put_test_engine(cfg2, Some(&kv_url2), &s3_url2, 2);
    let comp2 = tokio::time::timeout(
        Duration::from_secs(2),
        put::run_put_job(
            inner2.clone(),
            make_put_job(&inner2, vec![offload_key(134), offload_key(135)]),
        ),
    )
    .await
    .unwrap();
    assert_eq!(comp2.failures, vec![FAIL_OK, FAIL_SKIPPED]);
    assert_eq!(inner2.metrics.put_seg_objects.load(Ordering::Relaxed), 1);
    assert_eq!(inner2.metrics.bytes_put.load(Ordering::Relaxed), 16);
    assert_eq!(inner2.metrics.put_orphan_bytes.load(Ordering::Relaxed), 8);
    assert_eq!(inner2.control.lock().unwrap().pending_publishes.len(), 1);
    let recs2 = seen2.lock().unwrap();
    assert_eq!(
        recs2
            .iter()
            .filter(|r| r.method == "POST" && r.path.contains("delete="))
            .count(),
        0
    );
}

#[tokio::test]
async fn put_stale_ns_publish_drop_counts_orphan_bytes() {
    for advisory in [false, true] {
        let (kv_url, _kv_seen) = spawn_http_server(|req| {
            if req.path.ends_with("/claim") {
                (200, br#"{"results":["granted"]}"#.to_vec())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await;
        let (s3_url, _seen) = spawn_full_http_server(|req| {
            if req.method == "PUT" {
                FullResp::new(200)
            } else {
                FullResp::new(404).body(b"{}".to_vec())
            }
        })
        .await;
        let mut cfg = base_cfg();
        if advisory {
            cfg["write_policy"]["claim_mode"] = json!("advisory");
        }
        let (_engine, inner, _buf) = put_test_engine(cfg, Some(&kv_url), &s3_url, 1);
        let mut job = make_put_job(&inner, vec![offload_key(136)]);
        job.ns_id = "stale-ns".into();
        let comp = put::run_put_job(inner.clone(), job).await;
        assert_eq!(comp.failures, vec![FAIL_OK]);
        assert_eq!(comp.bytes, 8);
        assert!(inner.control.lock().unwrap().pending_publishes.is_empty());
        assert_eq!(inner.metrics.dropped_publishes.load(Ordering::Relaxed), 1);
        assert_eq!(
            inner
                .metrics
                .dropped_publishes_stale_ns
                .load(Ordering::Relaxed),
            1
        );
        assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 8);
        assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 1);
        assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 8);
    }
}

#[tokio::test]
async fn flush_publish_requeue_queue_full_counts_orphan_bytes() {
    let entered = Arc::new(AtomicBool::new(false));
    let entered_srv = entered.clone();
    let (kv_url, _seen) = spawn_full_http_server(move |req| {
        if req.path.ends_with("/publish") {
            entered_srv.store(true, Ordering::SeqCst);
            FullResp::new(500).delay(Duration::from_millis(100))
        } else {
            FullResp::new(404).body(b"{}".to_vec())
        }
    })
    .await;
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.control.lock().unwrap().kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
    let ns_now = inner.current_ns_id();
    let mk = |key: String| ObjMeta {
        key,
        len: 8,
        pos: 0,
        parent: "-".into(),
        class: "auto".into(),
        xxh3: "00".into(),
        durability: String::new(),
        seg: String::new(),
        seg_off: 0,
        mac: String::new(),
    };
    let initial: Vec<ObjMeta> = (0..PENDING_PUBLISHES_CAP)
        .map(|i| mk(format!("old{i}")))
        .collect();
    inner.enqueue_publishes(&ns_now, initial);
    let flush_inner = inner.clone();
    let handle = tokio::spawn(async move { flush_pending_publishes(&flush_inner).await });
    for _ in 0..200 {
        if entered.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    assert!(
        entered.load(Ordering::SeqCst),
        "publish request not started"
    );
    // Publish batch (500) was removed from the queue; add 500 new entries
    // to fill the freed slots before the failed batch is requeued.
    let newer: Vec<ObjMeta> = (0..PUBLISH_BATCH_MAX_OBJS)
        .map(|i| mk(format!("new{i}")))
        .collect();
    inner.enqueue_publishes(&ns_now, newer);
    assert_eq!(
        inner.control.lock().unwrap().pending_publishes.len(),
        PENDING_PUBLISHES_CAP
    );
    let ok = handle.await.unwrap();
    assert!(!ok);
    assert_eq!(
        inner.metrics.dropped_publishes.load(Ordering::Relaxed),
        PUBLISH_BATCH_MAX_OBJS as u64
    );
    assert_eq!(
        inner
            .metrics
            .dropped_publishes_queue_full
            .load(Ordering::Relaxed),
        PUBLISH_BATCH_MAX_OBJS as u64
    );
    assert_eq!(
        inner.metrics.put_orphan_bytes.load(Ordering::Relaxed),
        (PUBLISH_BATCH_MAX_OBJS * 8) as u64
    );
    assert_eq!(
        inner.control.lock().unwrap().pending_publishes.len(),
        PENDING_PUBLISHES_CAP
    );
}

#[test]
fn dp01_classify_matches_contract_table() {
    use Outcome::*;
    let l = JobKind::Load;
    let s = JobKind::Store;
    assert_eq!(classify(l, &[], false, None), Ok);
    assert_eq!(classify(l, &[FAIL_OK, FAIL_OK], false, None), Ok);
    assert_eq!(
        classify(l, &[FAIL_OK, FAIL_NOT_FOUND, FAIL_CANCELLED], true, None),
        TransferTimeout
    );
    assert_eq!(
        classify(l, &[FAIL_OK, FAIL_NOT_FOUND, FAIL_CANCELLED], false, None),
        Partial
    );
    assert_eq!(
        classify(l, &[FAIL_CANCELLED, FAIL_CANCELLED], false, None),
        Cancelled
    );
    assert_eq!(
        classify(l, &[FAIL_NOT_FOUND, FAIL_CORRUPT], false, None),
        Error
    );
    assert_eq!(
        classify(l, &[FAIL_SKIPPED, FAIL_SKIPPED], false, None),
        Error
    );
    assert_eq!(
        classify(l, &[FAIL_CANCELLED], false, Some(Outcome::Stopped)),
        Stopped
    );
    assert_eq!(
        classify(s, &[FAIL_OK, FAIL_CANCELLED], false, None),
        Partial
    );
    assert_eq!(
        classify(s, &[FAIL_NOT_FOUND, FAIL_CANCELLED], false, None),
        Error
    );
    assert_eq!(
        classify(s, &[FAIL_CANCELLED, FAIL_CANCELLED], false, None),
        Cancelled
    );
    assert_eq!(
        classify(s, &[FAIL_SKIPPED, FAIL_SKIPPED], false, None),
        Skipped
    );
    assert_eq!(
        classify(s, &[FAIL_SKIPPED, FAIL_CANCELLED], false, None),
        Cancelled
    );
    for o in [
        Ok,
        Partial,
        Stopped,
        Infeasible,
        QueueExpired,
        NoFirstByte,
        TransferTimeout,
        Skipped,
        Cancelled,
        Error,
    ] {
        assert!(!o.as_str().is_empty());
    }
}

#[test]
fn dp01_complete_fills_timing_and_outcome() {
    let submitted = Instant::now() - Duration::from_millis(60);
    let started = submitted + Duration::from_millis(20);
    let c = complete(
        JobKind::Load,
        11,
        submitted,
        Some(started),
        vec![true, false],
        vec![FAIL_OK, FAIL_NOT_FOUND],
        8,
        false,
        None,
        7,
    );
    assert_eq!(c.job_id, 11);
    assert_eq!(c.outcome, Outcome::Partial);
    assert_eq!(c.retries, 0);
    assert_eq!(c.release_token, 7);
    assert!(
        c.queue_seconds > 0.015 && c.queue_seconds < 0.08,
        "q={}",
        c.queue_seconds
    );
    assert!(c.service_seconds > 0.0);
    assert!(c.seconds >= c.service_seconds);
    assert!((c.finished_at - mono_finished_at()).abs() < 5.0);

    let queued = complete(
        JobKind::Store,
        12,
        submitted,
        None,
        vec![false],
        vec![FAIL_CANCELLED],
        0,
        false,
        Some(Outcome::QueueExpired),
        0,
    );
    assert_eq!(queued.outcome, Outcome::QueueExpired);
    assert_eq!(queued.service_seconds, 0.0);
    assert!((queued.queue_seconds - queued.seconds).abs() < 1e-6);
}

#[test]
fn dp01_mono_finished_at_is_absolute_monotonic_clock() {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: valid out pointer, CLOCK_MONOTONIC always exists on Linux.
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
    }
    let expect = ts.tv_sec as f64 + ts.tv_nsec as f64 * 1e-9;
    let got = mono_finished_at();
    assert!((got - expect).abs() < 1.0, "got={got} expect={expect}");
}

#[test]
fn dp01_version_is_exported() {
    assert_eq!(__version__(), env!("CARGO_PKG_VERSION"));
    assert!(!__version__().is_empty());
}

#[test]
fn dp02_frontier_dedups_requests_receipts_and_ignores_bad_keys() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    let k = offload_key(5);
    assert_eq!(inner.note_frontier_raw(&k, "req-a"), 1);
    assert_eq!(inner.note_frontier_raw(&k, "req-a"), 1);
    assert_eq!(inner.note_frontier_raw(&k, "req-b"), 2);
    assert_eq!(engine.frontier_count(&k), 2);

    let k2 = offload_key(6);
    let kid2 = key_id_string(&k2).unwrap();
    inner.enqueue_frontier_count(kid2, 2);
    assert_eq!(engine.frontier_count(&k2), 2);

    assert_eq!(inner.note_frontier_raw(&[1, 2, 3], "req"), 0);
    assert_eq!(engine.frontier_count(&[1, 2, 3]), 0);
    assert!(
        inner
            .stats_map()
            .get("frontier_len")
            .copied()
            .unwrap_or(0.0)
            >= 2.0
    );

    inner.frontier.clear(&inner.metrics);
    assert_eq!(engine.frontier_count(&k), 0);
    assert_eq!(inner.frontier.len(), 0);
}

#[test]
fn dp02_note_put_breaker_sampling_and_write_rows() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    note_put(&inner, FAIL_SKIPPED, 3, 0.0);
    assert_eq!(inner.metrics.write_rows_busy.load(Ordering::Relaxed), 0);
    note_put(&inner, FAIL_CANCELLED, 2, 0.0);
    note_put(&inner, FAIL_CONFIG, 1, 0.0);
    let now_s = mono_now_ms() as f64 / 1000.0;
    let (samples, errors) = inner.write_breaker.lock().unwrap().window_counts(now_s);
    assert_eq!((samples, errors), (0, 0));
    assert_eq!(
        inner.metrics.write_rows_cancelled.load(Ordering::Relaxed),
        2
    );
    assert_eq!(inner.metrics.write_rows_error.load(Ordering::Relaxed), 1);

    note_put(&inner, FAIL_TRANSIENT, 1, 0.01);
    note_put(&inner, FAIL_OK, 1, 0.01);
    let (samples, errors) = inner.write_breaker.lock().unwrap().window_counts(now_s);
    assert_eq!((samples, errors), (2, 1));
    assert_eq!(inner.metrics.write_rows_written.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.write_rows_error.load(Ordering::Relaxed), 2);
}

#[test]
fn dp02_probe_key_uses_authorized_prefix_and_inst16() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    let i16 = inst16("inst-1");
    assert_eq!(i16.len(), 16);
    assert_eq!(probe_key(&inner), format!("kv/_kvs3_probe/{i16}"));
    assert!(probe_key(&inner).starts_with("kv/"));
}

#[test]
fn av01_register_409_sets_bits_and_200_preserves_other_reasons() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.set_block_bit(BLOCK_NONE_HASH, true);
    inner.set_block_bit(BLOCK_WEIGHTS_UNVERIFIED, true);
    let ns = inner.ns.read().unwrap().clone();
    let rej = RegisterResponse {
        status: "mismatch".into(),
        fields: vec!["bucket".into(), "ns_id".into()],
        ..Default::default()
    };
    handle_register_409(&inner, &ns, &rej);
    let b = inner.block.load(Ordering::Relaxed);
    assert_ne!(b & BLOCK_BUCKET, 0);
    assert_ne!(b & BLOCK_DESCRIPTOR, 0);
    assert_eq!(
        inner.metrics.register_rejected_snapshot().get("bucket"),
        Some(&1)
    );
    assert_eq!(
        inner.metrics.register_rejected_snapshot().get("ns_id"),
        Some(&1)
    );
    let stats = inner.stats_map();
    assert_eq!(stats.get("register_rejected_total:bucket"), Some(&1.0));

    // 200 clears descriptor/bucket/duplicate only.
    let ok = RegisterResponse {
        status: "ok".into(),
        ..Default::default()
    };
    handle_register_ok(&inner, &ok);
    let b = inner.block.load(Ordering::Relaxed);
    assert_eq!(b & (BLOCK_DESCRIPTOR | BLOCK_BUCKET | BLOCK_DUPLICATE), 0);
    assert_ne!(b & BLOCK_NONE_HASH, 0);
    assert_ne!(b & BLOCK_WEIGHTS_UNVERIFIED, 0);
}

#[test]
fn av01_authority_temp_bucket_sets_write_block_and_recovers() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    let before = inner.metrics.config_error_count();
    let resp = RegisterResponse {
        status: "ok".into(),
        authority: Some(Authority {
            bucket: "kv-test-bucket".into(),
            temp_bucket: "other-temp".into(),
            meta_bucket: "other-meta".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    handle_register_ok(&inner, &resp);
    assert_ne!(
        inner.write_block.load(Ordering::Relaxed) & WRITE_BLOCK_TEMP_BUCKET,
        0
    );
    assert_eq!(inner.metrics.config_error_count(), before + 1);
    assert!(!inner.write_gate_ready());
    assert!(inner.is_read_ready());

    // Matching authority (empty temp_bucket == main bucket) clears it.
    let resp2 = RegisterResponse {
        status: "ok".into(),
        authority: Some(Authority {
            bucket: "kv-test-bucket".into(),
            temp_bucket: String::new(),
            meta_bucket: "kvcat-meta".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    handle_register_ok(&inner, &resp2);
    assert_eq!(
        inner.write_block.load(Ordering::Relaxed) & WRITE_BLOCK_TEMP_BUCKET,
        0
    );
    assert!(inner.write_gate_ready());
}

#[test]
fn c042_post_close_drain_failed_submits_complete_with_contract_codes() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    inner.exec.slots.configure(4);

    // Closed v1 read admission: one FAIL_LOCAL completion, queue untouched.
    inner.closed.store(true, Ordering::SeqCst);
    engine
        .submit_get(
            70,
            vec![0],
            vec![offload_key(1)],
            vec![4],
            vec![vec![]],
            0,
            5.0,
        )
        .unwrap();
    let comps = engine.poll();
    assert_eq!(comps.len(), 1);
    assert_eq!(comps[0].failures, vec![FAIL_LOCAL]);
    assert!(inner.queue.lock().unwrap().reads.is_empty());
    assert_eq!(inner.budget.lock().unwrap().inflight_write_bytes, 0);

    // Draining write admission: one FAIL_SKIPPED completion.
    inner.closed.store(false, Ordering::SeqCst);
    inner.draining.store(true, Ordering::SeqCst);
    engine
        .submit_put(
            71,
            vec![0],
            vec![offload_key(2)],
            r#"[{"key":"","pos":0,"parent":"-","class":"auto"}]"#,
        )
        .unwrap();
    let comps = engine.poll();
    assert_eq!(comps.len(), 1);
    assert_eq!(comps[0].failures, vec![FAIL_SKIPPED]);
    assert!(inner.queue.lock().unwrap().puts.is_empty());
    assert_eq!(inner.budget.lock().unwrap().inflight_write_bytes, 0);
    engine
        .submit_get(
            72,
            vec![0],
            vec![offload_key(3)],
            vec![4],
            vec![vec![]],
            0,
            5.0,
        )
        .unwrap();
    let comps = engine.poll();
    assert_eq!(comps.len(), 1);
    assert_eq!(comps[0].failures, vec![FAIL_LOCAL]);

    // FAILED v2 executor admission: one FAIL_LOCAL, no active job.
    inner.draining.store(false, Ordering::SeqCst);
    inner.exec.set_bit(read_exec::EXEC_FAILED);
    inner
        .exec
        .submit(&inner, make_get_job(&inner, vec![offload_key(4)]));
    let comps = engine.poll();
    assert_eq!(comps.len(), 1);
    assert_eq!(comps[0].failures, vec![FAIL_LOCAL]);
    assert_eq!(inner.exec.active(), 0);
    assert!(!inner.exec.slots.is_held(0));
}

#[tokio::test]
async fn c042_dispatcher_fails_queued_v1_reads_on_failed() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    let job = make_get_job(&inner, vec![offload_key(5)]);
    inner.queue.lock().unwrap().reads.push(job);
    inner.exec.set_bit(read_exec::EXEC_FAILED);
    let h = tokio::spawn(dispatcher_loop(inner.clone()));
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(c) = inner.completions.lock().unwrap().pop_front() {
            assert_eq!(c.failures, vec![FAIL_LOCAL]);
            break;
        }
        assert!(Instant::now() < deadline, "dispatcher did not complete job");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(inner.queue.lock().unwrap().reads.is_empty());
    inner.closed.store(true, Ordering::SeqCst);
    h.abort();
}

#[test]
fn c043_lifecycle_state_machine_waits_and_rejects_region_conflicts() {
    use std::sync::mpsc;
    let life = Lifecycle::new();
    let spec = RegionSpec {
        addr: 0x1000,
        rows: 4,
        len: Some(64),
    };
    assert!(matches!(life.enter_start(&spec), EnterStart::Run));
    let other = RegionSpec {
        addr: 0x2000,
        rows: 4,
        len: Some(64),
    };
    // While Starting, another start/close waits rather than deadlocking.
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|s| {
        let l = &life;
        s.spawn(move || {
            let e = l.enter_close();
            tx.send(matches!(e, EnterClose::Run)).unwrap();
        });
        std::thread::sleep(Duration::from_millis(30));
        assert!(rx.try_recv().is_err(), "close must wait during Starting");
        life.finish_start(true);
        assert!(rx.recv_timeout(Duration::from_secs(1)).unwrap());
    });
    assert_eq!(life.state_name(), "closing");
    life.finish_close();
    assert_eq!(life.state_name(), "closed");
    assert!(matches!(life.enter_start(&spec), EnterStart::Closed));

    // Duplicate start: same region idempotent, different region conflicts.
    let life2 = Lifecycle::new();
    assert!(matches!(life2.enter_start(&spec), EnterStart::Run));
    life2.finish_start(true);
    assert!(matches!(life2.enter_start(&spec), EnterStart::AlreadySame));
    assert!(matches!(life2.enter_start(&other), EnterStart::Conflict));
    assert_eq!(life2.state_name(), "started");

    // Panic/unwind in start must reset Starting via the Drop guard so close
    // does not block forever.
    let life3 = Lifecycle::new();
    assert!(matches!(life3.enter_start(&spec), EnterStart::Run));
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = StartFinish {
            life: &life3,
            ok: false,
        };
        panic!("start exploded");
    }));
    assert!(panicked.is_err());
    assert_eq!(life3.state_name(), "created");
    assert!(matches!(life3.enter_close(), EnterClose::Run));
    life3.finish_close();
}

fn publish_obj(i: usize) -> ObjMeta {
    ObjMeta {
        key: format!("k{i}"),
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

#[tokio::test]
async fn c047_cancelled_flush_requeues_publish_and_release_batches() {
    let (kv_url, _seen) = spawn_full_http_server(|req| {
        if req.path.ends_with("/publish") || req.path.ends_with("/release") {
            FullResp::new(200)
                .body(br#"{"published":1,"skipped":0,"seq":1,"timeline":1}"#.to_vec())
                .delay(Duration::from_millis(400))
        } else {
            FullResp::new(404).body(b"{}".to_vec())
        }
    })
    .await;
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.control.lock().unwrap().kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
    let ns = inner.current_ns_id();
    inner.enqueue_publishes(&ns, vec![publish_obj(1), publish_obj(2)]);
    inner.enqueue_releases(&ns, vec!["rel-a".into(), "rel-b".into()]);
    let t0 = Instant::now();
    let _ = tokio::time::timeout(Duration::from_millis(30), flush_pending_publishes(&inner)).await;
    assert!(t0.elapsed() < Duration::from_millis(200));
    // Future cancellation must requeue taken publishes and releases.
    let c = inner.control.lock().unwrap();
    assert_eq!(c.pending_publishes.len(), 2);
    assert_eq!(c.pending_releases.len(), 2);
}

#[tokio::test]
async fn c047_close_flush_loop_drains_more_than_one_batch() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls2 = calls.clone();
    let (kv_url, _seen) = spawn_full_http_server(move |req| {
        if req.path.ends_with("/publish") {
            calls2.fetch_add(1, Ordering::SeqCst);
            FullResp::new(200)
                .body(br#"{"published":32,"skipped":0,"seq":1,"timeline":1}"#.to_vec())
        } else {
            FullResp::new(404).body(b"{}".to_vec())
        }
    })
    .await;
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.control.lock().unwrap().kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
    inner.publish_row_mode.store(true, Ordering::Relaxed);
    let ns = inner.current_ns_id();
    inner.enqueue_publishes(&ns, (0..100).map(publish_obj).collect());
    flush_pending_until_empty_or(&inner, Duration::from_secs(3)).await;
    assert!(inner.control.lock().unwrap().pending_publishes.is_empty());
    assert!(
        calls.load(Ordering::SeqCst) >= 4,
        "expected repeated batches, got {}",
        calls.load(Ordering::SeqCst)
    );
}

#[test]
fn c054_delta_token_discards_remaining_chunks_after_snapshot_change() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    {
        let mut c = inner.control.lock().unwrap();
        c.seq = 5;
        c.local_generation = String::new();
    }
    inner.timeline.store(7, Ordering::Release);
    let token = DeltaToken {
        ns_id: inner.current_ns_id(),
        generation: String::new(),
        timeline: 7,
        start_seq: 5,
    };
    let d = Delta {
        seq: 6,
        adds: (0..600)
            .map(|i| ObjMeta {
                key: format!("old-{i}"),
                len: 8,
                pos: 0,
                parent: "-".into(),
                class: "auto".into(),
                xxh3: "00".into(),
                durability: String::new(),
                seg: String::new(),
                seg_off: 0,
                mac: String::new(),
            })
            .collect(),
        removes: Vec::new(),
        tentative: Vec::new(),
        ..Default::default()
    };
    let mut fired = false;
    let applied = apply_delta_batched(&inner, &d, 100, &token, || {
        if !fired {
            fired = true;
            // Simulate a newer snapshot install between chunks.
            let mut p = inner.presence.write().unwrap();
            p.reset();
            drop(p);
            inner.control.lock().unwrap().seq = 100;
        }
    });
    assert!(!applied);
    assert_eq!(inner.control.lock().unwrap().seq, 100);
    assert_eq!(inner.presence.read().unwrap().add_count(), 0);
    assert!(!engine.maybe_present(b"old-0"));
    // A stale starting sequence is rejected before applying anything.
    let token2 = DeltaToken {
        ns_id: inner.current_ns_id(),
        generation: String::new(),
        timeline: 7,
        start_seq: 5,
    };
    let applied2 = apply_delta_batched(&inner, &d, 100, &token2, || {});
    assert!(!applied2);
    assert_eq!(inner.control.lock().unwrap().seq, 100);
    assert_eq!(inner.presence.read().unwrap().add_count(), 0);
}

fn temp_weights_dir(tag: &str) -> std::path::PathBuf {
    let n = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::path::PathBuf::from(format!(
        "/tmp/opencode/kvs3-{tag}-{}-{n}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn c050_fp_request_drain_and_ack_contract() {
    let dir = temp_weights_dir("c050");
    let vf = dir.join("version.json");
    std::fs::write(&vf, r#"{"state":"ready","version":"v1","model_fp":"aa"}"#).unwrap();
    let mut cfg = base_cfg();
    cfg["namespace"]["weights_epoch"] = json!("fenced");
    cfg["namespace"]["weights_version_file"] = json!(vf.to_string_lossy().to_string());
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    {
        let mut c = inner.control.lock().unwrap();
        c.local_epoch = 0;
        c.local_generation = "g0".into();
        c.observed_epoch = 0;
        c.observed_generation = "g0".into();
        c.weights_epoch_obs = Some((0, "g0".into()));
    }
    // Startup/verify flow: ready file without verified result -> Verifying.
    ensure_python();
    let (state, nonce, pair) = Python::with_gil(|py| engine.fp_request(py, None).unwrap());
    assert_eq!(state, Some(1));
    assert_eq!(nonce, "");
    let (dn, fn_) = pair.expect("ready file requests a recompute pair");
    // Wrong fingerprint -> FpMismatch (state 2).
    Python::with_gil(|py| engine.submit_weights_fp(py, dn, fn_, "ff", None).unwrap());
    let (state2, _, _) = Python::with_gil(|py| engine.fp_request(py, None).unwrap());
    assert_eq!(state2, Some(2));
    // Correct fingerprint opens (first switch target queued; state 6).
    Python::with_gil(|py| engine.submit_weights_fp(py, dn, fn_, "aa", None).unwrap());
    let (state3, _, _) = Python::with_gil(|py| engine.fp_request(py, None).unwrap());
    assert_eq!(state3, Some(6));
    assert_ne!(inner.block.load(Ordering::Relaxed) & BLOCK_FENCED, 0);
    {
        let mut c = inner.control.lock().unwrap();
        assert_eq!(
            c.switch_weights_id.as_ref().map(|id| id.version.as_str()),
            Some("v1")
        );
        // Simulate the successful switch commit for the next drain checks.
        c.weights_open = Some(fence::Open {
            id: fence::WeightsId {
                epoch: 0,
                gen: "g0".into(),
                version: "v1".into(),
                fp: "aa".into(),
            },
            drain_no: c.drain_counter,
        });
        c.weights_verified = None;
        c.weights_armed = None;
        c.switch_weights_id = None;
        c.switch_target = None;
    }
    let (st, _, _) = Python::with_gil(|py| engine.fp_request(py, None).unwrap());
    assert_eq!(st, Some(0));
    assert_eq!(inner.block.load(Ordering::Relaxed) & BLOCK_FENCED, 0);

    // fence_drain increments drain_no, clears verified/epoch observation.
    let d0 = engine.fence_drain();
    assert!(d0 >= 1);
    assert!(inner.control.lock().unwrap().weights_epoch_obs.is_none());
    assert!(inner.control.lock().unwrap().weights_verified.is_none());
    // Loading JSON yields nonce + state 5 and writes the ack file.
    std::fs::write(
        &vf,
        r#"{"state":"loading","version":"v2","nonce":"abcd1234abcd1234"}"#,
    )
    .unwrap();
    let (st_load, nonce_load, pair_load) = Python::with_gil(|py| {
        let b = PyBytes::new(py, &[1u8; 32]);
        engine.fp_request(py, Some(&b)).unwrap()
    });
    assert_eq!(st_load, Some(5));
    assert_eq!(nonce_load, "abcd1234abcd1234");
    assert!(pair_load.is_none());
    let inst = kvs3_common::key::inst16("inst-1");
    assert_eq!(inst.len(), 16);
    let ack_path = dir
        .join("version.json.ack")
        .join(&kvs3_common::ns::sha256_hex(b"inst-1")[..16]);
    let ack: Value = serde_json::from_str(&std::fs::read_to_string(&ack_path).unwrap()).unwrap();
    assert_eq!(ack["nonce"], json!("abcd1234abcd1234"));
    assert_eq!(ack["state"], json!(5));
    assert!(ack.get("boot").is_some());

    // Ready after loading is confirmed; after drain requires verification.
    std::fs::write(&vf, r#"{"state":"ready","version":"v2","model_fp":"bb"}"#).unwrap();
    inner.control.lock().unwrap().weights_epoch_obs = Some((0, "g0".into()));
    let (st_v, _, pair_v) = Python::with_gil(|py| engine.fp_request(py, None).unwrap());
    assert_eq!(st_v, Some(1));
    let (dn2, fn2) = pair_v.expect("drained ready file needs verification");
    Python::with_gil(|py| engine.submit_weights_fp(py, dn2, fn2, "bb", None).unwrap());
    let (st_sw, _, _) = Python::with_gil(|py| engine.fp_request(py, None).unwrap());
    assert_eq!(st_sw, Some(6));
    let c = inner.control.lock().unwrap();
    let id = c.switch_weights_id.as_ref().unwrap();
    assert_eq!(id.version, "v2");
    assert_eq!(id.fp, "bb");
    drop(c);
    // Legacy raw text is accepted as a ready version and still requests a
    // fresh verification pair after another drain.
    std::fs::write(&vf, "raw-legacy-version").unwrap();
    engine.fence_drain();
    let (st_raw, _, pair_raw) = Python::with_gil(|py| engine.fp_request(py, None).unwrap());
    assert_eq!(st_raw, Some(5)); // NoEpoch after drain until heartbeat
    assert!(pair_raw.is_some());
    // Old fence APIs remain available for compatibility.
    engine.fence();
    assert!(inner.control.lock().unwrap().fenced);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn c050_legacy_static_fp_verification_bits_work_with_new_ffi() {
    ensure_python();
    let engine = make_engine();
    let inner = engine.inner.clone();
    let (st, _, pair) = Python::with_gil(|py| engine.fp_request(py, None).unwrap());
    assert_eq!(st, Some(1));
    assert_ne!(
        inner.block.load(Ordering::Relaxed) & BLOCK_WEIGHTS_UNVERIFIED,
        0
    );
    let (dn, fn_) = pair.unwrap();
    Python::with_gil(|py| engine.submit_weights_fp(py, dn, fn_, "aa", None).unwrap());
    assert_eq!(
        inner.block.load(Ordering::Relaxed) & BLOCK_WEIGHTS_UNVERIFIED,
        0
    );
    let (st2, _, _) = Python::with_gil(|py| engine.fp_request(py, None).unwrap());
    assert_eq!(st2, Some(0));
    Python::with_gil(|py| engine.submit_weights_fp(py, dn, fn_, "cc", None).unwrap());
    assert_ne!(
        inner.block.load(Ordering::Relaxed) & BLOCK_WEIGHTS_MISMATCH,
        0
    );
}

#[tokio::test]
async fn c050_initial_init_fenced_ready_file_does_not_block_without_verifier() {
    let dir = temp_weights_dir("c050-init");
    let vf = dir.join("version.json");
    std::fs::write(&vf, r#"{"state":"ready","version":"v1","model_fp":"aa"}"#).unwrap();
    let (kv_url, _seen) = spawn_http_server(|req| {
        if req.path.starts_with("/v1/epoch") {
            return (200, br#"{"epoch":3,"generation":"gen3"}"#.to_vec());
        }
        if req.path.ends_with("/snapshot") {
            let ns = ns_from_path(&req.path, "snapshot");
            let body = format!(r#"{{"ns":"{ns}","seq":7,"keys":0,"filter":null,"built_at_ms":0}}"#);
            return (200, body.into_bytes());
        }
        if req.path.ends_with("/register") {
            return (200, br#"{"status":"ok"}"#.to_vec());
        }
        (404, b"{}".to_vec())
    })
    .await;
    let (s3_url, _s3seen) =
        spawn_http_server(|_| (200, b"<ListBucketResult></ListBucketResult>".to_vec())).await;
    let mut cfg = base_cfg();
    cfg["catalog_url"] = json!(kv_url);
    cfg["endpoints"] = json!([s3_url.clone()]);
    cfg["namespace"]["weights_epoch"] = json!("fenced");
    cfg["namespace"]["weights_version_file"] = json!(vf.to_string_lossy().to_string());
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
        vec![s3_url],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    )));
    tokio::time::timeout(Duration::from_secs(3), initial_init(&inner))
        .await
        .expect("initial_init must not block without a verifier")
        .unwrap();
    assert!(inner.ready.load(Ordering::SeqCst));
    let c = inner.control.lock().unwrap();
    assert_eq!(
        c.weights_open.as_ref().map(|op| op.id.version.as_str()),
        Some("v1")
    );
    assert!(!c.fenced);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cs01_none_hash_clear_preserves_other_block_bits() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    engine.verify_nonehash(b"seed-one");
    engine.verify_nonehash(b"seed-two");
    assert_ne!(inner.block.load(Ordering::Relaxed) & BLOCK_NONE_HASH, 0);
    assert!(!inner.set_block_bit(BLOCK_WEIGHTS_MISMATCH, true));
    assert!(!inner.is_read_ready());
    // Matching fingerprint clears only NONE_HASH.
    engine.verify_nonehash(b"seed-one");
    assert_eq!(inner.block.load(Ordering::Relaxed), BLOCK_WEIGHTS_MISMATCH);
    assert!(!inner.is_read_ready());
    assert!(inner.set_block_bit(BLOCK_WEIGHTS_MISMATCH, false));
    assert_eq!(inner.block.load(Ordering::Relaxed), 0);
    assert!(inner.is_read_ready());
}

#[tokio::test]
async fn c020_plain_501_to_rdma_request_declines_and_retries_http() {
    let body: Vec<u8> = (0..8u8).map(|i| 0x60 + i).collect();
    let engine = make_engine_v(cfg_with_rdma(1000, 100));
    let inner = engine.inner.clone();
    let k = offload_key(71);
    let kid = key_id_string(&k).unwrap();
    let ns_id = inner.current_ns_id();
    let body_srv = body.clone();
    let ns_srv = ns_id.clone();
    let kid_srv = kid.clone();
    let (url, seen) = spawn_full_http_server(move |req| {
        if req.headers.contains_key("x-rustfs-nixl-buffer") {
            FullResp::new(501).body(b"<Error><Code>NotImplemented</Code></Error>".to_vec())
        } else {
            let xxh = kvs3_common::xxh3::xxh3_hex(&body_srv);
            FullResp::new(200)
                .header("Content-Length", "8")
                .header("etag", "\"e1\"")
                .header("x-amz-meta-kv-ns", ns_srv.clone())
                .header("x-amz-meta-kv-key", kid_srv.clone())
                .header("x-amz-meta-kv-parent", "-")
                .header("x-amz-meta-kv-xxh3", xxh)
                .body(body_srv.clone())
        }
    })
    .await;
    inner.ready.store(true, Ordering::SeqCst);
    inner.control.lock().unwrap().s3 = Some(Arc::new(S3Store::new(
        vec![url],
        "kv-test-bucket",
        "us-east-1",
        s3_creds(),
    )));
    let mut buf = vec![0u8; 8];
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 1, 8) });
    *inner.slot_region.write().unwrap() = Some(region);
    inner.set_rdma_transport(Arc::new(crate::rdma::SimulatedRdmaTransport::new()));
    let job = make_get_job(&inner, vec![k]);
    let comp = get::run_get_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(comp.release_token, 0);
    assert_eq!(&buf[..8], body.as_slice());
    assert_eq!(inner.metrics.rdma_declines.load(Ordering::Relaxed), 1);
    assert_eq!(inner.metrics.rdma_uncertain.load(Ordering::Relaxed), 0);
    let records = seen.lock().unwrap();
    assert_eq!(records.len(), 2);
    assert!(records[0].headers.contains_key("x-rustfs-nixl-buffer"));
    assert!(!records[1].headers.contains_key("x-rustfs-nixl-buffer"));
}

#[tokio::test]
async fn c024_mac_mismatch_is_local_not_corrupt_and_non5xx_does_not_feed_breaker() {
    // Bad MAC -> FAIL_LOCAL, no corrupt report, key cooldown.
    let body: Vec<u8> = (0..8u8).map(|i| 0x30 + i).collect();
    let k = offload_key(81);
    let kid = key_id_string(&k).unwrap();
    let ns_id = {
        let e = make_engine();
        e.inner.current_ns_id()
    };
    let xxh = kvs3_common::xxh3::xxh3_hex(&body);
    let body_srv = body.clone();
    let kid_srv = kid.clone();
    let (url, _seen) = spawn_full_http_server(move |_req| {
        FullResp::new(200)
            .header("Content-Length", "8")
            .header("etag", "\"e1\"")
            .header("x-amz-meta-kv-ns", ns_id.clone())
            .header("x-amz-meta-kv-key", kid_srv.clone())
            .header("x-amz-meta-kv-parent", "-")
            .header("x-amz-meta-kv-xxh3", xxh.clone())
            .header("x-amz-meta-kv-mac", "deadbeef")
            .body(body_srv.clone())
    })
    .await;
    let cfg = base_cfg();
    let mut buf = Vec::new();
    let (engine, inner) = setup_get_engine(cfg, url.clone(), 1, &mut buf);
    {
        let mut c = inner.control.lock().unwrap();
        c.mac_key = Some(b"secret".to_vec());
        c.mac_key_derived = Some(kvs3_common::xxh3::kv_mac_key_from_secret(b"secret"));
    }
    let job = make_get_job(&inner, vec![k.clone()]);
    let comp = get::run_get_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_LOCAL]);
    assert!(inner.metrics.verify_fail_count("mac") >= 1);
    {
        let ctrl = inner.control.lock().unwrap();
        assert!(ctrl.report_buf.corrupt.is_empty());
        assert!(ctrl.report_buf.absent.is_empty());
    }
    assert!(!inner
        .presence
        .read()
        .unwrap()
        .is_absent(&kid, mono_now_ms()));
    assert!(inner
        .presence
        .read()
        .unwrap()
        .in_cooldown(&kid, mono_now_ms()));
    drop(engine);

    // 20+ 403/404 failures keep the read breaker closed (only final 5xx/408/429
    // count as breaker samples).
    for (status, code) in [(403u16, "AccessDenied"), (404u16, "NoSuchKey")] {
        let (url, _seen) = spawn_http_server(move |_req| {
            (
                status,
                format!("<Error><Code>{code}</Code></Error>").into_bytes(),
            )
        })
        .await;
        let mut buf = Vec::new();
        let (engine2, inner2) = setup_get_engine(base_cfg(), url, 1, &mut buf);
        for i in 0..22u8 {
            let job = make_get_job(&inner2, vec![offload_key(100 + i)]);
            let _ = get::run_get_job(inner2.clone(), job).await;
        }
        let now_s = mono_now_ms() as f64 / 1000.0;
        let (_, errs) = inner2.breaker.lock().unwrap().window_counts(now_s);
        assert_eq!(errs, 0, "status {status} must not feed breaker");
        assert_eq!(inner2.breaker.lock().unwrap().state_code(), 0);
        drop(engine2);
    }
}

#[tokio::test]
async fn c028_segment_403_records_config_error_without_orphan_bytes() {
    let row0: Vec<u8> = (0..8).map(|i| 0x10u8 + i).collect();
    let row1: Vec<u8> = (0..8).map(|i| 0x20u8 + i).collect();
    let cfg = set_segment_io(base_cfg(), 2, 268_435_456, 4);
    let (s3_url, _seen) = spawn_seg_put_server(Some(403), 0).await;
    let mut buf = Vec::new();
    let (_engine, inner) = setup_put_engine(cfg, s3_url, 2, &mut buf, None);
    buf[..8].copy_from_slice(&row0);
    buf[8..16].copy_from_slice(&row1);
    attach_granted_kvcat(&inner, 2).await;
    let before = inner.metrics.config_error_count();
    let job = make_put_job(&inner, vec![offload_key(61), offload_key(62)]);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK, FAIL_OK]);
    assert_eq!(inner.metrics.put_seg_fallbacks.load(Ordering::Relaxed), 1);
    assert!(inner.metrics.config_error_count() > before);
    assert_eq!(inner.metrics.put_orphan_bytes.load(Ordering::Relaxed), 0);
    assert_eq!(inner.metrics.put_attempts.load(Ordering::Relaxed), 3);
    assert_eq!(inner.metrics.put_attempt_bytes.load(Ordering::Relaxed), 32);
}

#[tokio::test]
async fn c029_claim_ttl_follows_expandable_job_deadline() {
    let (kv_url, kv_seen) = spawn_http_server(|req| {
        if req.path.ends_with("/claim") {
            let v: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
            let n = v["keys"].as_array().map(|a| a.len()).unwrap_or(1);
            (
                200,
                serde_json::to_vec(&json!({"results": vec!["granted"; n]})).unwrap(),
            )
        } else if req.path.ends_with("/publish") {
            (
                200,
                br#"{"published":1,"skipped":0,"seq":1,"timeline":0}"#.to_vec(),
            )
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let (s3_url, _seen) = spawn_http_server(|req| {
        if req.method == "PUT" {
            (200, Vec::new())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let mut cfg = base_cfg();
    cfg["features"] = json!({"write_partial_grant": true});
    let (_engine, inner, _buf) = put_test_engine(cfg, Some(&kv_url), &s3_url, 1);
    let mut job = make_put_job(&inner, vec![offload_key(1)]);
    job.deadline = Instant::now() + Duration::from_secs(120);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    let seen = kv_seen.lock().unwrap();
    let claim = seen.iter().find(|r| r.path.ends_with("/claim")).unwrap();
    let body: Value = serde_json::from_slice(&claim.body).unwrap();
    assert_eq!(body["ttl_s"], 130);
}

#[tokio::test]
async fn c030_advisory_partial_grant_uses_sync_claim_retry() {
    use std::sync::atomic::AtomicUsize;
    let claim_calls = Arc::new(AtomicUsize::new(0));
    let cc = claim_calls.clone();
    let (kv_url, _kv_seen) = spawn_full_http_server(move |req| {
        if req.path.ends_with("/claim") {
            let v: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
            let n = v["keys"].as_array().map(|a| a.len()).unwrap_or(1);
            let call = cc.fetch_add(1, Ordering::SeqCst);
            let body = serde_json::to_vec(&json!({"results": vec!["granted"; n]})).unwrap();
            let resp = FullResp::new(200).body(body);
            if call == 0 {
                resp.delay(Duration::from_millis(1500))
            } else {
                resp.delay(Duration::from_millis(20))
            }
        } else if req.path.ends_with("/publish") {
            FullResp::new(200).body(br#"{"published":1,"skipped":0,"seq":1,"timeline":0}"#.to_vec())
        } else {
            FullResp::new(404)
        }
    })
    .await;
    let (s3_url, s3_seen) = spawn_http_server(|req| {
        if req.method == "PUT" {
            (200, Vec::new())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let mut cfg = base_cfg();
    cfg["features"] = json!({"write_partial_grant": true});
    cfg["write_policy"]["claim_mode"] = json!("advisory");
    let (_engine, inner, _buf) = put_test_engine(cfg, Some(&kv_url), &s3_url, 1);
    let mut job = make_put_job(&inner, vec![offload_key(1)]);
    job.deadline = Instant::now() + Duration::from_secs(10);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.failures, vec![FAIL_OK]);
    assert_eq!(comp.bytes, 8);
    assert!(claim_calls.load(Ordering::SeqCst) >= 2);
    assert!(inner.metrics.claim_retries.load(Ordering::Relaxed) >= 1);
    assert_eq!(inner.control.lock().unwrap().pending_publishes.len(), 1);
    assert!(s3_seen.lock().unwrap().iter().any(|r| r.method == "PUT"));
}

#[tokio::test]
async fn c031_prefix_hole_skips_rows_after_tombstoned_and_refunds() {
    let (kv_url, _kv_seen) = spawn_http_server(|req| {
        if req.path.ends_with("/claim") {
            let v: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
            let n = v["keys"].as_array().map(|a| a.len()).unwrap_or(0);
            let mut results = vec!["granted"; n];
            if n > 40 {
                results[40] = "tombstoned";
            }
            (
                200,
                serde_json::to_vec(&json!({"results": results})).unwrap(),
            )
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let (s3_url, s3_seen) = spawn_http_server(|req| {
        if req.method == "PUT" {
            (200, Vec::new())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let mut cfg = base_cfg();
    cfg["features"] = json!({"write_partial_grant": true});
    let (_engine, inner, _buf) = put_test_engine(cfg, Some(&kv_url), &s3_url, 48);
    let keys: Vec<Vec<u8>> = (0..48u8).map(|i| offload_key(i + 1)).collect();
    let kids: Vec<String> = keys.iter().map(|k| key_id_string(k).unwrap()).collect();
    let job = make_put_job(&inner, keys);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert_eq!(comp.bytes, 40 * 8);
    assert!(comp.failures[..40].iter().all(|&c| c == FAIL_OK));
    assert!(comp.failures[40..].iter().all(|&c| c == FAIL_SKIPPED));
    let recs = s3_seen.lock().unwrap();
    let puts: Vec<&ReqRecord> = recs.iter().filter(|r| r.method == "PUT").collect();
    assert_eq!(puts.len(), 40);
    assert!(!puts.iter().any(|r| r.path.contains(&kids[41])));
    assert_eq!(inner.metrics.write_rows_busy.load(Ordering::Relaxed), 1);
    assert_eq!(
        inner
            .metrics
            .write_budget_refunded_bytes
            .load(Ordering::Relaxed),
        8 * 8
    );
    assert!(inner.metrics.put_rate_bytes_per_s.load(Ordering::Relaxed) > 0);
}

#[tokio::test]
async fn c036_busy_unclaimed_claim_retries_and_put_rate() {
    let (kv_url, _kv_seen) = spawn_http_server(|req| {
        if req.path.ends_with("/claim") {
            (200, br#"{"results":["busy","tombstoned"]}"#.to_vec())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    inner.control.lock().unwrap().kvcat = Some(Arc::new(KvcatClient::new(&kv_url, None)));
    let job = make_put_job(&inner, vec![offload_key(1), offload_key(2)]);
    let comp = put::run_put_job(inner.clone(), job).await;
    assert!(comp.failures.iter().all(|&c| c == FAIL_SKIPPED));
    assert_eq!(inner.metrics.write_rows_busy.load(Ordering::Relaxed), 2);

    let (kv_url2, _seen2) = spawn_http_server(|req| {
        if req.path.ends_with("/claim") {
            (500, b"{}".to_vec())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let (s3_url, _s3_seen) = spawn_http_server(|req| {
        if req.method == "PUT" {
            (200, Vec::new())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let mut cfg = base_cfg();
    cfg["write_policy"]["allow_unclaimed_writes"] = json!(true);
    let (engine2, inner2, _buf) = put_test_engine(cfg, Some(&kv_url2), &s3_url, 2);
    let mut job2 = make_put_job(&inner2, vec![offload_key(3), offload_key(4)]);
    job2.deadline = Instant::now() + Duration::from_secs(5);
    let comp2 = put::run_put_job(inner2.clone(), job2).await;
    assert_eq!(comp2.failures, vec![FAIL_OK, FAIL_OK]);
    assert!(inner2.metrics.claim_retries.load(Ordering::Relaxed) >= 1);
    assert_eq!(
        inner2.metrics.write_rows_unclaimed.load(Ordering::Relaxed),
        2
    );
    let stats = inner2.stats_map();
    assert!(stats.get("claim_retries").copied().unwrap_or(0.0) >= 1.0);
    assert!(stats.get("put_rate_bytes_per_s").copied().unwrap_or(0.0) > 0.0);
    let sids: Vec<usize> = engine2.drain_samples().iter().map(|(s, _)| *s).collect();
    assert!(
        sids.contains(&3) && sids.contains(&5),
        "put object_seconds missing: {sids:?}"
    );
}

#[test]
fn c025_concurrent_credential_refresh_is_single_flight_and_preserves_store() {
    let base = std::path::PathBuf::from("/tmp/opencode");
    let _ = std::fs::create_dir_all(&base);
    let path = base.join(format!("kvs3-creds-c025-{}.json", std::process::id()));
    std::fs::write(
        &path,
        r#"{"access_key_id":"ak1","secret_access_key":"sk1","session_token":null}"#,
    )
    .unwrap();
    let mut c = base_cfg();
    c["credentials_file"] = json!(path.to_string_lossy());
    let engine = make_engine_v(c);
    let inner = engine.inner.clone();
    let s3 = refresh_s3_credentials(&inner).unwrap();
    assert_eq!(s3.credential_generation(), 1);
    std::fs::write(
        &path,
        r#"{"access_key_id":"ak2","secret_access_key":"sk2","session_token":"tok"}"#,
    )
    .unwrap();
    inner.creds_refresh.lock().unwrap().last_ms = None;
    let mut handles = Vec::new();
    for _ in 0..32 {
        let i = inner.clone();
        handles.push(std::thread::spawn(move || {
            refresh_s3_credentials(&i).unwrap()
        }));
    }
    for h in handles {
        let got = h.join().unwrap();
        assert!(Arc::ptr_eq(&got, &s3));
    }
    assert_eq!(s3.credential_generation(), 2);
    assert_eq!(
        inner
            .control
            .lock()
            .unwrap()
            .s3
            .as_ref()
            .unwrap()
            .credential_generation(),
        2
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn c041_poison_scoped_to_engine_on_current_thread() {
    let a = make_engine();
    let b = make_engine();
    a.inner.ready.store(true, Ordering::SeqCst);
    b.inner.ready.store(true, Ordering::SeqCst);
    a.inner.refresh_hot();
    b.inner.refresh_hot();
    assert!(a.read_ready());
    assert!(b.read_ready());
    let ia = a.inner.clone();
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _g = ia.control.lock().unwrap();
        panic!("poison A control");
    }));
    assert!(!a.read_ready());
    assert!(a.inner.exec.bit_set(crate::read_exec::EXEC_FAILED));
    assert!(b.read_ready());
    assert!(!b.inner.exec.bit_set(crate::read_exec::EXEC_FAILED));
    let _ = a.lookup_probe(&offload_key(1));
}

#[test]
fn c044_drop_is_bounded_and_joins_prefault() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    let mut buf = vec![0u8; 4 * 8];
    let region = Arc::new(unsafe { SlotRegion::new(buf.as_mut_ptr(), 4, 8) });
    *inner.slot_region.write().unwrap() = Some(region.clone());
    let stop = inner.prefault_stop.clone();
    stop.store(false, Ordering::SeqCst);
    let stats = inner.prefault_stats.clone();
    let h = crate::slots::spawn_prefault(region, stop.clone(), stats).unwrap();
    *inner.prefault_handle.lock().unwrap() = Some(h);
    let t0 = Instant::now();
    drop(engine);
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "drop took {:?}",
        t0.elapsed()
    );
    assert!(inner.closed.load(Ordering::Relaxed));
    assert!(inner.prefault_stop.load(Ordering::Relaxed));
    assert!(inner.prefault_handle.lock().unwrap().is_none());
    assert!(inner.slot_region.read().unwrap().is_none());
}

#[test]
fn c045_start_failure_undoes_state_cleanly() {
    use pyo3::Python;
    crate::tests::ensure_python();
    let mut cfg = base_cfg();
    cfg["startup_probe"] = json!("fail");
    cfg["features"] = json!({"prefault": true});
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    {
        let mut c = inner.control.lock().unwrap();
        c.kvcat = Some(Arc::new(KvcatClient::new("http://127.0.0.1:2", None)));
        c.s3 = Some(Arc::new(S3Store::new(
            vec!["http://127.0.0.1:1".into()],
            "kv-test-bucket",
            "us-east-1",
            s3_creds(),
        )));
    }
    let mut buf = vec![0u8; 4 * 8];
    let addr = buf.as_mut_ptr() as usize;
    let res = Python::with_gil(|py| engine.start(py, addr, 4, Some(buf.len())));
    assert!(res.is_err());
    assert!(inner.prefault_handle.lock().unwrap().is_none());
    assert!(inner.prefault_stop.load(Ordering::Relaxed));
    assert!(inner.slot_region.read().unwrap().is_none());
    assert!(!inner.started.load(Ordering::Relaxed));
    assert_eq!(inner.exec.bits.load(Ordering::Acquire), 0);
    assert!(inner.rt_handle.lock().unwrap().is_none());
    assert_eq!(inner.exec.demand().0, 0);
    drop(buf);
}

#[test]
fn c046_fail_clears_ready_hot_and_ends_live_jobs() {
    let mut cfg = base_cfg();
    cfg["features"] = json!({"hot_ready": true, "read_exec": "v2", "endpoint_health": "off"});
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    inner.refresh_hot();
    assert!(engine.read_ready());
    inner.exec.slots.configure(4);
    inner.exec.submit(
        &inner,
        make_get_job(&inner, vec![offload_key(1), offload_key(2)]),
    );
    inner.fail("test", "fail semantics");
    assert!(!engine.read_ready());
    assert!(!engine.write_ready());
    assert_eq!(inner.stats_map().get("ready"), Some(&0.0));
    assert!(inner.exec.bit_set(crate::read_exec::EXEC_FAILED));
    assert_ne!(inner.hot.load(Ordering::Acquire) & HOT_FAILED, 0);
    assert_eq!(inner.exec.active(), 0);
    let comp = inner.completions.lock().unwrap().pop_front().unwrap();
    assert!(comp.failures.iter().all(|&c| c == FAIL_CANCELLED));
}

#[tokio::test]
async fn c048_supervise_catches_mk_panic_and_gives_up() {
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    let before = kvs3_common::supervise::panic_total();
    let calls = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    {
        let calls = calls.clone();
        let stop = stop.clone();
        let task = tokio::spawn(kvs3_common::supervise::supervised(
            "c048_once",
            1,
            stop.clone(),
            |_| {},
            move || {
                let calls = calls.clone();
                let stop = stop.clone();
                async move {
                    if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                        panic!("mk panic once");
                    }
                    stop.store(true, Ordering::SeqCst);
                }
            },
        ));
        task.await.unwrap();
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(kvs3_common::supervise::panic_total() > before);

    let gave_up = Arc::new(AtomicBool::new(false));
    let g = gave_up.clone();
    let calls2 = Arc::new(AtomicUsize::new(0));
    let calls2_outer = calls2.clone();
    let c2 = calls2.clone();
    let stop2 = Arc::new(AtomicBool::new(false));
    let task = tokio::spawn(kvs3_common::supervise::supervised(
        "c048_giveup",
        2,
        stop2,
        move |_| g.store(true, Ordering::SeqCst),
        move || {
            let calls2 = c2.clone();
            async move {
                calls2.fetch_add(1, Ordering::SeqCst);
                panic!("mk panic always");
            }
        },
    ));
    task.await.unwrap();
    assert!(gave_up.load(Ordering::SeqCst));
    assert!(calls2_outer.load(Ordering::SeqCst) >= 3);
}

#[test]
fn c040_block_bit_writers_update_hot_bits_atomically() {
    let mut cfg = base_cfg();
    cfg["features"] = json!({"hot_ready": true});
    let engine = make_engine_v(cfg);
    let inner = engine.inner.clone();
    inner.ready.store(true, Ordering::SeqCst);
    inner.refresh_hot();
    assert!(inner.is_read_ready());
    inner.set_block_bit(BLOCK_NONE_HASH, true);
    assert_ne!(inner.hot.load(Ordering::Acquire) & HOT_MISS_ONLY, 0);
    assert!(!inner.is_read_ready());
    inner.set_block_bit(BLOCK_NONE_HASH, false);
    assert_eq!(inner.hot.load(Ordering::Acquire) & HOT_MISS_ONLY, 0);
    let mut hs = Vec::new();
    for bit in [BLOCK_NONE_HASH, BLOCK_DESCRIPTOR] {
        let i = inner.clone();
        hs.push(std::thread::spawn(move || {
            for k in 0..500 {
                i.set_block_bit(bit, k % 2 == 0);
            }
        }));
    }
    for h in hs {
        h.join().unwrap();
    }
    inner.set_block_bit(BLOCK_NONE_HASH, false);
    inner.set_block_bit(BLOCK_DESCRIPTOR, false);
    assert_eq!(inner.block.load(Ordering::Acquire), 0);
    assert_eq!(inner.hot.load(Ordering::Acquire) & HOT_MISS_ONLY, 0);
    assert!(inner.is_read_ready());
}

#[test]
fn c268_caps_advertise_only_implemented_features() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    let caps = crate::engine_caps(&inner);
    for c in [
        "snap_fuzzy",
        "bf16",
        "timeline",
        "permits",
        "publish_replay",
    ] {
        assert!(caps.iter().any(|x| x == c), "missing cap {c}: {caps:?}");
    }
    for absent in ["mac_v2", "seg2_read", "seg2_write"] {
        assert!(
            !caps.iter().any(|x| x == absent),
            "unimplemented {absent} advertised: {caps:?}"
        );
    }
}

#[test]
fn c060_real_put_emits_object_seconds_samples() {
    let engine = make_engine();
    let inner = engine.inner.clone();
    inner.push_sample(3, 0.01);
    inner.push_sample(5, 0.02);
    inner.push_sample(1, 0.03);
    let got = engine.drain_samples();
    let mut sids: Vec<usize> = got.iter().map(|(s, _)| *s).collect();
    sids.sort();
    assert_eq!(sids, vec![1, 3, 5]);
}

#[test]
fn c057_python_log_bridge_preserves_kv_dict() {
    use pyo3::types::PyDict;
    use pyo3::Python;
    crate::tests::ensure_python();
    Python::with_gil(|py| {
        let dict = PyDict::new(py);
        dict.set_item("k", "v").unwrap();
        dict.set_item("n", 7).unwrap();
        let pairs = crate::py_kv_pairs(Some(dict.as_any()));
        assert!(pairs.contains(&("k".to_string(), "v".to_string())));
        assert!(pairs.contains(&("n".to_string(), "7".to_string())));
        crate::log_event("c057_event", "info", "hello", "abcd", Some(dict.as_any()));
    });
}

#[tokio::test]
async fn c073_engine_negotiates_and_decodes_bf16_snapshot() {
    use kvs3_common::bf16::Bf16;
    use kvs3_common::snapfmt::{encode_snapshot_bf16, DecodedSnapshot};
    let empty = Bf16::build(&[]).unwrap();
    let bf16_bytes = encode_snapshot_bf16("ns-c073", 5, 0, 11, 7, &empty);
    let (url, seen) = spawn_http_server(move |req| {
        if req.path.contains("/snapshot") {
            (200, bf16_bytes.clone())
        } else {
            (404, b"{}".to_vec())
        }
    })
    .await;
    let client = KvcatClient::new(&url, None);
    let decoded: DecodedSnapshot = client.snapshot_filter("ns-c073", true).await.unwrap();
    assert_eq!(decoded.timeline, 7);
    assert!(matches!(
        decoded.filter,
        Some(kvs3_common::snapfmt::Filter::Bf16(_))
    ));
    assert!(seen.lock().unwrap()[0].path.contains("filter=bf16"));
    let _ = client.snapshot_filter("ns-c073", false).await.unwrap();
    assert!(!seen.lock().unwrap()[1].path.contains("filter=bf16"));

    // Engine registers bf16 capability; negotiation flag flips only when the
    // server echoes it in RegisterResponse.caps.
    let engine = make_engine();
    let inner = engine.inner.clone();
    assert!(!inner.bf16_negotiated());
    assert!(crate::engine_caps(&inner).iter().any(|c| c == "bf16"));
    let resp = RegisterResponse {
        caps: vec!["bf16".into()],
        ..Default::default()
    };
    crate::handle_register_ok(&inner, &resp);
    assert!(inner.bf16_negotiated());
    let resp_no = RegisterResponse {
        caps: vec!["timeline".into()],
        ..Default::default()
    };
    crate::handle_register_ok(&inner, &resp_no);
    assert!(!inner.bf16_negotiated());
}

#[test]
fn c269_drain_flush_ms_preserves_buffered_puts_and_publishes() {
    use pyo3::Python;
    crate::tests::ensure_python();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (kv_url, kv_seen) = rt.block_on(async {
        spawn_http_server(|req| {
            if req.path.ends_with("/claim") {
                let v: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                let n = v["keys"].as_array().map(|a| a.len()).unwrap_or(1);
                (
                    200,
                    serde_json::to_vec(&json!({"results": vec!["granted"; n]})).unwrap(),
                )
            } else if req.path.ends_with("/publish") {
                (
                    200,
                    br#"{"published":1,"skipped":0,"seq":1,"timeline":0}"#.to_vec(),
                )
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await
    });
    let (s3_url, s3_seen) = rt.block_on(async {
        spawn_http_server(|req| {
            if req.method == "PUT" {
                (200, Vec::new())
            } else {
                (404, b"{}".to_vec())
            }
        })
        .await
    });
    let (engine, inner, _buf) = put_test_engine(base_cfg(), Some(&kv_url), &s3_url, 10);
    *inner.rt_handle.lock().unwrap() = Some(rt.handle().clone());
    // Queue 10 single-row PUT jobs without starting the dispatcher, then
    // drain with flush_ms=2000: buffered rows must upload and publish.
    for i in 0..10usize {
        let key = offload_key(20 + i as u8);
        let kid = key_id_string(&key).unwrap();
        engine
            .submit_put(
                200 + i as u64,
                vec![i as i32],
                vec![key],
                &json!([{"key": kid, "pos": i}]).to_string(),
            )
            .unwrap();
    }
    assert_eq!(inner.queue.lock().unwrap().puts.len(), 10);
    rt.handle().spawn(crate::dispatcher_loop(inner.clone()));
    Python::with_gil(|py| engine.drain(py, true, 2000));
    let comps: Vec<CompletionData> = inner.completions.lock().unwrap().drain(..).collect();
    assert_eq!(comps.len(), 10, "all buffered jobs completed");
    assert!(
        comps.iter().all(|c| c.failures == vec![FAIL_OK]),
        "drain cancelled buffered stores: {:?}",
        comps.iter().map(|c| &c.failures).collect::<Vec<_>>()
    );
    let puts = s3_seen
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.method == "PUT")
        .count();
    assert_eq!(puts, 10);
    let publishes = kv_seen
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.path.ends_with("/publish"))
        .count();
    assert!(publishes >= 1, "drain did not flush pending publishes");
    *inner.rt_handle.lock().unwrap() = None;
}
