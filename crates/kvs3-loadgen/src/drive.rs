//! drive: open-loop per-instance kvcat load generator.
//!
//! Requests are scheduled at planned instants and latency is measured from the
//! planned time, so server backlog is counted rather than hidden by client
//! waiting. Samples are stored as u32 microseconds and exact quantiles are
//! taken after sorting.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kvs3_common::ns::Descriptor;
use kvs3_common::proto::{
    ClaimRequest, ClaimResponse, Delta, FrontierReport, HeartbeatRequest, ObjMeta, PublishRequest,
    PublishResponse, RegisterRequest, ReportRequest,
};
use kvs3_common::s3::http1::{HttpClient, HttpConfig};
use serde_json::json;
use tokio::time::Instant;

use crate::keys::KeyStream;

struct Metrics {
    claim_us: Mutex<Vec<u32>>,
    snap_us: Mutex<Vec<u32>>,
    vis_us: Mutex<Vec<u32>>,
    claim_timeouts: AtomicU64,
    claim_total: AtomicU64,
    claim_ok: AtomicU64,
    snap_ok: AtomicU64,
    snap_total: AtomicU64,
}

impl Metrics {
    fn new(claim_cap: usize, snap_cap: usize, vis_cap: usize) -> Self {
        Self {
            claim_us: Mutex::new(Vec::with_capacity(claim_cap)),
            snap_us: Mutex::new(Vec::with_capacity(snap_cap)),
            vis_us: Mutex::new(Vec::with_capacity(vis_cap)),
            claim_timeouts: AtomicU64::new(0),
            claim_total: AtomicU64::new(0),
            claim_ok: AtomicU64::new(0),
            snap_ok: AtomicU64::new(0),
            snap_total: AtomicU64::new(0),
        }
    }
}

struct RunCtx {
    client: HttpClient,
    kvcat: String,
    s3: String,
    data_bucket: String,
    ns: String,
    token: Option<String>,
    keys: KeyStream,
    capacity: u64,
    next_row: AtomicU64,
    metrics: Metrics,
    visibility: Mutex<HashMap<String, Instant>>,
    instances: Vec<String>,
    pending: Arc<AtomicUsize>,
    notify: Arc<tokio::sync::Notify>,
    stop: AtomicBool,
    start: Instant,
    startup_max_us: AtomicU64,
    job_rng: AtomicU64,
    pub_rng: AtomicU64,
}

impl RunCtx {
    fn spawn<F>(self: &Arc<Self>, fut: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        self.pending.fetch_add(1, Ordering::SeqCst);
        let pending = self.pending.clone();
        let notify = self.notify.clone();
        tokio::spawn(async move {
            fut.await;
            if pending.fetch_sub(1, Ordering::SeqCst) == 1 {
                notify.notify_waiters();
            }
        });
    }

    fn next_job_rng(&self) -> u64 {
        let mut cur = self.job_rng.load(Ordering::Relaxed);
        loop {
            let mut x = cur;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            match self
                .job_rng
                .compare_exchange_weak(cur, x, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return x,
                Err(v) => cur = v,
            }
        }
    }

    fn next_pub_rng(&self) -> u64 {
        let mut cur = self.pub_rng.load(Ordering::Relaxed);
        loop {
            let mut x = cur;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            match self
                .pub_rng
                .compare_exchange_weak(cur, x, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return x,
                Err(v) => cur = v,
            }
        }
    }
}

fn us_u32(d: Duration) -> u32 {
    d.as_micros().min(u32::MAX as u128) as u32
}

fn quantile(sorted: &[u32], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 * q).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[idx] as f64
}

fn sorted(m: &Mutex<Vec<u32>>) -> Vec<u32> {
    let mut v = m.lock().unwrap().clone();
    v.sort_unstable();
    v
}

fn environment_id() -> String {
    #[cfg(target_os = "linux")]
    {
        let record = kvs3_bench::hostcpu::build_fingerprint();
        kvs3_bench::hostcpu::env_id(&record)
    }
    #[cfg(not(target_os = "linux"))]
    {
        // Non-Linux builds still emit a schema-valid placeholder; Linux
        // builds use the shared hoststat fingerprint.
        "0000000000000000".to_string()
    }
}

fn result_invalid_reasons(
    claim_total: u64,
    claim_ok: u64,
    snap_total: u64,
    snap_ok: u64,
    build_id: &str,
    artifact_sha256: &str,
) -> Vec<String> {
    let mut out = Vec::new();
    if build_id.is_empty() || build_id == "unknown" {
        out.push("missing_build_id".to_string());
    }
    if artifact_sha256.is_empty() || artifact_sha256.chars().all(|c| c == '0') {
        out.push("missing_artifact_sha256".to_string());
    } else if artifact_sha256.len() != 64 || !artifact_sha256.chars().all(|c| c.is_ascii_hexdigit())
    {
        out.push("invalid_artifact_sha256".to_string());
    }
    if claim_total == 0 {
        out.push("no_claim_samples".to_string());
    }
    if claim_ok == 0 {
        out.push("no_successful_claims".to_string());
    }
    if snap_total == 0 {
        out.push("no_snapshot_samples".to_string());
    }
    let snap_success = if snap_total > 0 {
        snap_ok as f64 / snap_total as f64
    } else {
        0.0
    };
    if snap_total > 0 && snap_success < 0.99 {
        out.push("snapshot_success_ratio<0.99".to_string());
    }
    out
}

fn result_asserts(
    claim_total: u64,
    claim_ok: u64,
    snap_total: u64,
    snap_ok: u64,
) -> Vec<serde_json::Value> {
    let snap_success = if snap_total > 0 {
        snap_ok as f64 / snap_total as f64
    } else {
        0.0
    };
    vec![
        json!({"id": "drive-claim-samples", "op": ">=", "limit": 1.0, "pass": claim_total >= 1}),
        json!({"id": "drive-claim-success", "op": ">=", "limit": 1.0, "pass": claim_ok >= 1}),
        json!({"id": "drive-snapshot-success-ratio", "op": ">=", "limit": 0.99, "pass": snap_total > 0 && snap_success >= 0.99}),
    ]
}

fn boot_id_for(instance: &str) -> String {
    if let Some(rest) = instance.strip_prefix("loadgen-") {
        if let Ok(idx) = rest.parse::<usize>() {
            return format!("boot-{idx}");
        }
    }
    format!("boot-{instance}")
}

fn json_headers(token: &Option<String>) -> BTreeMap<String, String> {
    let mut h = BTreeMap::new();
    h.insert("content-type".into(), "application/json".into());
    if let Some(t) = token {
        h.insert("authorization".into(), format!("Bearer {t}"));
    }
    h
}

fn auth_headers(token: &Option<String>) -> BTreeMap<String, String> {
    let mut h = BTreeMap::new();
    if let Some(t) = token {
        h.insert("authorization".into(), format!("Bearer {t}"));
    }
    h
}

async fn send(
    client: &HttpClient,
    method: &str,
    url: &str,
    headers: &BTreeMap<String, String>,
    body: Option<&[u8]>,
) -> Result<kvs3_common::s3::http1::RawResponse, String> {
    client
        .request(method, url, headers, body)
        .await
        .map_err(|e| e.to_string())
}

async fn fetch_snapshot(ctx: &Arc<RunCtx>, planned: Instant) -> Result<u64, String> {
    let url = format!("{}/v1/ns/{}/snapshot", ctx.kvcat, ctx.ns);
    let resp = send(&ctx.client, "GET", &url, &auth_headers(&ctx.token), None).await;
    let latency = planned.elapsed();
    ctx.metrics.snap_total.fetch_add(1, Ordering::Relaxed);
    ctx.metrics.snap_us.lock().unwrap().push(us_u32(latency));
    match resp {
        Ok(r) if r.status == 200 => {
            if r.body.len() < 25 || &r.body[..8] != b"KVS3SNP2" {
                return Err("bad snapshot magic".into());
            }
            let seq = u64::from_le_bytes(r.body[9..17].try_into().unwrap());
            ctx.metrics.snap_ok.fetch_add(1, Ordering::Relaxed);
            Ok(seq)
        }
        Ok(r) => Err(format!("snapshot status {}", r.status)),
        Err(e) => Err(e),
    }
}

async fn startup_instance(ctx: Arc<RunCtx>, idx: usize, applied: Arc<AtomicU64>) {
    let inst = ctx.instances[idx].clone();
    let delay_ms = (idx as u64 * 7919) % 500;
    if delay_ms > 0 {
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    }
    let desc = Descriptor {
        ns_id: ctx.ns.clone(),
        fmt: 1,
        created_by: "loadgen".into(),
        created_at: "2026-01-01T00:00:00Z".into(),
        fields: json!({"model_fp": "loadgen", "hash_algo": "blake3"}),
        bucket: String::new(),
    };
    let reg = RegisterRequest {
        instance: inst.clone(),
        descriptor: serde_json::to_value(&desc).unwrap_or(json!({})),
        caps: Vec::new(),
        build_id: "loadgen".into(),
        boot_id: format!("boot-{idx}"),
        row_bytes: 16 * 1024 * 1024,
        deadline_cap_ms: 5000,
        timeline: 0,
    };
    let url = format!("{}/v1/ns/{}/register", ctx.kvcat, ctx.ns);
    let body = serde_json::to_vec(&reg).unwrap_or_default();
    let _ = send(
        &ctx.client,
        "POST",
        &url,
        &json_headers(&ctx.token),
        Some(&body),
    )
    .await;

    let planned = Instant::now();
    if let Ok(seq) = fetch_snapshot(&ctx, planned).await {
        applied.store(seq, Ordering::Relaxed);
    }
    let startup_us = ctx.start.elapsed().as_micros().min(u64::MAX as u128) as u64;
    let mut cur = ctx.startup_max_us.load(Ordering::Relaxed);
    while startup_us > cur {
        match ctx.startup_max_us.compare_exchange_weak(
            cur,
            startup_us,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => break,
            Err(v) => cur = v,
        }
    }
}

async fn heartbeat_loop(
    ctx: Arc<RunCtx>,
    inst: String,
    boot_id: String,
    applied: Arc<AtomicU64>,
    interval: Duration,
    phase: Duration,
) {
    let mut next = ctx.start + phase;
    while !ctx.stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        if next > now {
            tokio::time::sleep_until(next).await;
        }
        if ctx.stop.load(Ordering::Relaxed) {
            break;
        }
        let planned = next;
        let c = ctx.clone();
        let inst2 = inst.clone();
        let boot_id2 = boot_id.clone();
        let applied2 = applied.clone();
        c.clone().spawn(async move {
            let hb = HeartbeatRequest {
                ns: c.ns.clone(),
                epoch: None,
                read_demand_bytes_per_s: 0.0,
                write_demand_bytes_per_s: 0.0,
                read_weight: 1.0,
                write_weight: 1.0,
                applied_seq: applied2.load(Ordering::Relaxed),
                boot_id: boot_id2,
                caps: Vec::new(),
                hb_seq: 0,
                timeline: 0,
                read_used_bytes_per_s: 0.0,
                read_backlog_bytes: 0,
                put_backlog_bytes: 0,
                tentative_waiters: 0,
                get_permits_held: None,
                get_permits_cap: None,
                put_permits_held: None,
                put_permits_cap: None,
            };
            let body = serde_json::to_vec(&hb).unwrap_or_default();
            let url = format!("{}/v1/instances/{}/heartbeat", c.kvcat, inst2);
            let _ = planned;
            let _ = send(
                &c.client,
                "POST",
                &url,
                &json_headers(&c.token),
                Some(&body),
            )
            .await;
        });
        next += interval;
    }
}

async fn delta_loop(
    ctx: Arc<RunCtx>,
    _inst: String,
    applied: Arc<AtomicU64>,
    access: Arc<Mutex<VecDeque<String>>>,
    phase: Duration,
) {
    let interval = Duration::from_secs(1);
    let mut next = ctx.start + phase;
    while !ctx.stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        if next > now {
            tokio::time::sleep_until(next).await;
        }
        if ctx.stop.load(Ordering::Relaxed) {
            break;
        }
        let planned = next;
        let c = ctx.clone();
        let applied2 = applied.clone();
        let access2 = access.clone();
        c.clone().spawn(async move {
            let since = applied2.load(Ordering::Relaxed);
            let url = format!("{}/v1/ns/{}/delta?since={}", c.kvcat, c.ns, since);
            let _ = planned;
            match send(&c.client, "GET", &url, &auth_headers(&c.token), None).await {
                Ok(r) if r.status == 200 => {
                    if let Ok(d) = serde_json::from_slice::<Delta>(&r.body) {
                        let now_i = Instant::now();
                        for a in &d.adds {
                            if let Some(t0) = c.visibility.lock().unwrap().remove(&a.key) {
                                let lag = now_i.saturating_duration_since(t0);
                                c.metrics.vis_us.lock().unwrap().push(us_u32(lag));
                            }
                            let mut q = access2.lock().unwrap();
                            if q.len() < 4096 {
                                q.push_back(a.key.clone());
                            }
                        }
                        applied2.store(d.seq, Ordering::Relaxed);
                    }
                }
                Ok(r) if r.status == 410 => {
                    let planned_snap = Instant::now();
                    if let Ok(seq) = fetch_snapshot(&c, planned_snap).await {
                        applied2.store(seq, Ordering::Relaxed);
                    }
                }
                _ => {}
            }
        });
        next += interval;
    }
}

async fn report_loop(
    ctx: Arc<RunCtx>,
    inst: String,
    applied: Arc<AtomicU64>,
    access: Arc<Mutex<VecDeque<String>>>,
    interval: Duration,
    phase: Duration,
) {
    let mut next = ctx.start + phase;
    while !ctx.stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        if next > now {
            tokio::time::sleep_until(next).await;
        }
        if ctx.stop.load(Ordering::Relaxed) {
            break;
        }
        let planned = next;
        let mut keys = Vec::new();
        {
            let mut q = access.lock().unwrap();
            while keys.len() < 8 {
                match q.pop_front() {
                    Some(k) => keys.push(k),
                    None => break,
                }
            }
        }
        if !keys.is_empty() {
            let c = ctx.clone();
            let inst2 = inst.clone();
            let applied2 = applied.clone();
            c.clone().spawn(async move {
                let _ = planned;
                let frontier = keys
                    .first()
                    .map(|k| FrontierReport {
                        key: k.clone(),
                        req: inst2.clone(),
                    })
                    .into_iter()
                    .collect();
                let req = ReportRequest {
                    instance: inst2,
                    applied_seq: applied2.load(Ordering::Relaxed),
                    access: keys,
                    absent: Vec::new(),
                    corrupt: Vec::new(),
                    frontier,
                };
                let body = serde_json::to_vec(&req).unwrap_or_default();
                let url = format!("{}/v1/ns/{}/report", c.kvcat, c.ns);
                let _ = send(
                    &c.client,
                    "POST",
                    &url,
                    &json_headers(&c.token),
                    Some(&body),
                )
                .await;
            });
        }
        next += interval;
    }
}

async fn writer_job(ctx: Arc<RunCtx>, owner: String, start_idx: u64, count: u64, planned: Instant) {
    let mut pairs = Vec::with_capacity(count as usize);
    for i in start_idx..start_idx + count {
        pairs.push((i, ctx.keys.key_id(i)));
    }
    let keys: Vec<String> = pairs.iter().map(|(_, k)| k.clone()).collect();
    let claim = ClaimRequest {
        owner: owner.clone(),
        ttl_s: 60,
        keys: keys.clone(),
        boot_id: boot_id_for(&owner),
        est_ms: 0,
    };
    let body = serde_json::to_vec(&claim).unwrap_or_default();
    let url = format!("{}/v1/ns/{}/claim", ctx.kvcat, ctx.ns);
    let res = send(
        &ctx.client,
        "POST",
        &url,
        &json_headers(&ctx.token),
        Some(&body),
    )
    .await;
    let lat = planned.elapsed();
    ctx.metrics.claim_us.lock().unwrap().push(us_u32(lat));
    ctx.metrics.claim_total.fetch_add(1, Ordering::Relaxed);
    if lat > Duration::from_millis(1000) {
        ctx.metrics.claim_timeouts.fetch_add(1, Ordering::Relaxed);
    }
    let granted: Vec<u64> = match res {
        Ok(r) if r.status == 200 => {
            ctx.metrics.claim_ok.fetch_add(1, Ordering::Relaxed);
            match serde_json::from_slice::<ClaimResponse>(&r.body) {
                Ok(cr) => pairs
                    .iter()
                    .zip(cr.results.iter())
                    .filter(|(_, v)| v.as_str() == "granted")
                    .map(|((i, _), _)| *i)
                    .collect(),
                Err(_) => Vec::new(),
            }
        }
        _ => Vec::new(),
    };
    if granted.is_empty() {
        return;
    }
    // Simulated upload: metadata-only PUT to vs3.
    let mut upload_headers = BTreeMap::new();
    upload_headers.insert("content-type".into(), "application/octet-stream".into());
    for &i in &granted {
        let obj_key = ctx.keys.object_key(&ctx.ns, i);
        let url = format!("{}/{}/{}", ctx.s3, ctx.data_bucket, obj_key);
        upload_headers.insert("x-amz-meta-kv-ns".into(), ctx.ns.clone());
        upload_headers.insert("x-amz-meta-kv-key".into(), ctx.keys.key_id(i));
        upload_headers.insert("x-amz-meta-kv-xxh3".into(), ctx.keys.xxh3_hex(i));
        let _ = send(&ctx.client, "PUT", &url, &upload_headers, Some(&[])).await;
    }
    let objs: Vec<ObjMeta> = granted
        .iter()
        .map(|&i| ObjMeta {
            key: ctx.keys.key_id(i),
            len: ctx.keys.object_len(i),
            pos: ctx.keys.pos(i),
            parent: ctx.keys.parent_key_id(i).unwrap_or_else(|| "-".to_string()),
            class: "auto".to_string(),
            xxh3: ctx.keys.xxh3_hex(i),
            durability: String::new(),
            seg: String::new(),
            seg_off: 0,
            mac: String::new(),
        })
        .collect();
    let pubreq = PublishRequest { owner, objs };
    let body = serde_json::to_vec(&pubreq).unwrap_or_default();
    let url = format!("{}/v1/ns/{}/publish", ctx.kvcat, ctx.ns);
    let pub_res = send(
        &ctx.client,
        "POST",
        &url,
        &json_headers(&ctx.token),
        Some(&body),
    )
    .await;
    let done = Instant::now();
    if let Ok(r) = pub_res {
        if r.status == 200 {
            let published = serde_json::from_slice::<PublishResponse>(&r.body)
                .map(|p| p.published)
                .unwrap_or(0);
            if published > 0 {
                let mut vis = ctx.visibility.lock().unwrap();
                for (i, _) in pairs.iter() {
                    if granted.contains(i) {
                        vis.insert(ctx.keys.key_id(*i), done);
                    }
                }
            }
        }
    }
}

async fn writer_scheduler(ctx: Arc<RunCtx>, duration_s: f64, scale: f64) {
    let rows_per_s = 59.3 * scale;
    if rows_per_s <= 0.0 {
        return;
    }
    let interval_per_row = Duration::from_secs_f64(1.0 / rows_per_s);
    let end = ctx.start + Duration::from_secs_f64(duration_s);
    let mut next = ctx.start + Duration::from_millis(50);
    let mut rr = 0usize;
    while !ctx.stop.load(Ordering::Relaxed) && next < end {
        let now = Instant::now();
        if next > now {
            tokio::time::sleep_until(next).await;
        }
        if ctx.stop.load(Ordering::Relaxed) {
            break;
        }
        let planned = next;
        let r = ctx.next_job_rng();
        let job_size = 8 + (r % 505);
        let start_idx = ctx.next_row.fetch_add(job_size, Ordering::Relaxed);
        let rem = ctx.capacity.saturating_sub(start_idx);
        if rem > 0 {
            let count = job_size.min(rem);
            let owner = ctx
                .instances
                .get(rr % ctx.instances.len().max(1))
                .cloned()
                .unwrap_or_else(|| "loadgen-0".into());
            rr = rr.wrapping_add(1);
            let c = ctx.clone();
            c.clone().spawn(async move {
                writer_job(c, owner, start_idx, count, planned).await;
            });
        }
        next += interval_per_row * job_size as u32;
    }
}

fn read_rss_peak(pid: Option<u32>) -> u64 {
    let path = match pid {
        Some(p) => format!("/proc/{p}/status"),
        None => "/proc/self/status".to_string(),
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return 0;
    };
    for line in text.lines() {
        for name in ["VmHWM:", "VmRSS:"] {
            if let Some(rest) = line.strip_prefix(name) {
                let kb: u64 = rest
                    .split_whitespace()
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                if kb > 0 {
                    return kb * 1024;
                }
            }
        }
    }
    0
}

fn format_utc(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let (h, mi, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // civil_from_days (Howard Hinnant)
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

pub struct DriveOpts {
    pub kvcat: String,
    pub s3: String,
    pub data_bucket: String,
    pub ns: String,
    pub seed: String,
    pub instances: usize,
    pub duration_s: f64,
    pub scale: f64,
    pub heartbeat_hz: f64,
    pub capacity: u64,
    pub start: u64,
    pub token: Option<String>,
    pub out: Option<String>,
    pub rss_pid: Option<u32>,
    pub scenario: String,
    pub gate: String,
    pub path: String,
}

impl Default for DriveOpts {
    fn default() -> Self {
        Self {
            kvcat: "http://127.0.0.1:7070".into(),
            s3: "http://127.0.0.1:9100".into(),
            data_bucket: "kv".into(),
            ns: "ns".into(),
            seed: "0".into(),
            instances: 100,
            duration_s: 10.0,
            scale: 1.0,
            heartbeat_hz: 1.0,
            capacity: 1_000_000,
            start: 0,
            token: None,
            out: None,
            rss_pid: None,
            scenario: "kvcat-scale-load".into(),
            gate: "GN-04".into(),
            path: "loopback".into(),
        }
    }
}

pub async fn run(opts: DriveOpts) -> Result<serde_json::Value, String> {
    let http_cfg = HttpConfig {
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(30),
        write_timeout: Duration::from_secs(30),
        total_timeout: None,
        max_idle_per_host: 64,
        max_hosts: 1024,
        max_conn_age: Duration::from_secs(55),
        keepalive: true,
        keepalive_idle: Duration::from_secs(30),
        keepalive_interval: Duration::from_secs(10),
        keepalive_count: 3,
    };
    let client = HttpClient::with_config(http_cfg);
    let instances: Vec<String> = (0..opts.instances.max(1))
        .map(|i| format!("loadgen-{i:03}"))
        .collect();
    let expected_rows = (59.3 * opts.scale * opts.duration_s).max(1.0) as usize;
    let expected_vis = expected_rows.min(5_000_000);
    let expected_claims = (expected_rows / 8 + 16).min(2_000_000);
    let expected_snaps = (instances.len() * 4 + 16).min(100_000);
    let metrics = Metrics::new(expected_claims, expected_snaps, expected_vis);
    let start = Instant::now();
    let ctx = Arc::new(RunCtx {
        client,
        kvcat: opts.kvcat.trim_end_matches('/').to_string(),
        s3: opts.s3.trim_end_matches('/').to_string(),
        data_bucket: opts.data_bucket.clone(),
        ns: opts.ns.clone(),
        token: opts.token.clone(),
        keys: KeyStream::new(&opts.seed),
        capacity: opts.capacity,
        next_row: AtomicU64::new(opts.start),
        metrics,
        visibility: Mutex::new(HashMap::new()),
        instances: instances.clone(),
        pending: Arc::new(AtomicUsize::new(0)),
        notify: Arc::new(tokio::sync::Notify::new()),
        stop: AtomicBool::new(false),
        start,
        startup_max_us: AtomicU64::new(0),
        job_rng: AtomicU64::new(0x1234_5678_9ABC_DEF1),
        pub_rng: AtomicU64::new(0x0FED_CBA9_8765_4321),
    });
    let started_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let started_at = format_utc(started_at_ms / 1000);

    let hb_interval = Duration::from_secs_f64(1.0 / opts.heartbeat_hz.max(0.001));
    let report_interval = Duration::from_secs_f64(1.0 / opts.scale.max(0.001));
    let mut handles = Vec::new();
    for (idx, inst) in instances.iter().enumerate() {
        let c = ctx.clone();
        let inst_name = inst.clone();
        let i = idx;
        let hb_int = hb_interval;
        let rep_int = report_interval;
        let applied = Arc::new(AtomicU64::new(0));
        let access = Arc::new(Mutex::new(VecDeque::new()));
        let a1 = applied.clone();
        let a2 = applied.clone();
        let a3 = applied.clone();
        let ac1 = access.clone();
        let ac2 = access.clone();
        let hb_phase = Duration::from_millis((idx as u64 * 37) % hb_int.as_millis().max(1) as u64);
        let dl_phase = Duration::from_millis((idx as u64 * 53) % 1000);
        let rp_phase = Duration::from_millis((idx as u64 * 71) % rep_int.as_millis().max(1) as u64);
        handles.push(tokio::spawn(async move {
            startup_instance(c.clone(), i, a1).await;
            let c1 = c.clone();
            let inst1 = inst_name.clone();
            let boot1 = format!("boot-{i}");
            let c2 = c.clone();
            let inst2 = inst_name.clone();
            let c3 = c.clone();
            tokio::join!(
                heartbeat_loop(c1, inst1, boot1, a2, hb_int, hb_phase),
                delta_loop(c2, inst2, a3, ac1, dl_phase),
                report_loop(c3, inst_name, applied, ac2, rep_int, rp_phase)
            );
        }));
    }
    let ws_ctx = ctx.clone();
    let duration_s = opts.duration_s;
    let scale = opts.scale;
    let scheduler = tokio::spawn(async move {
        writer_scheduler(ws_ctx, duration_s, scale).await;
    });
    tokio::time::sleep(Duration::from_secs_f64(opts.duration_s.max(0.0))).await;
    ctx.stop.store(true, Ordering::SeqCst);
    let _ = scheduler.await;
    for h in handles {
        let _ = h.await;
    }
    let _ = tokio::time::timeout(Duration::from_secs(10), async {
        while ctx.pending.load(Ordering::SeqCst) > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    let elapsed = start.elapsed().as_secs_f64();
    let _ = ctx.next_pub_rng();

    let claim_sorted = sorted(&ctx.metrics.claim_us);
    let snap_sorted = sorted(&ctx.metrics.snap_us);
    let vis_sorted = sorted(&ctx.metrics.vis_us);
    let claim_total = ctx.metrics.claim_total.load(Ordering::Relaxed);
    let claim_ok = ctx.metrics.claim_ok.load(Ordering::Relaxed);
    let snap_total = ctx.metrics.snap_total.load(Ordering::Relaxed);
    let snap_ok = ctx.metrics.snap_ok.load(Ordering::Relaxed);
    let timeouts = ctx.metrics.claim_timeouts.load(Ordering::Relaxed);
    let claim_p99 = quantile(&claim_sorted, 0.99) / 1000.0;
    let claim_p999 = quantile(&claim_sorted, 0.999) / 1000.0;
    let snap_p99 = quantile(&snap_sorted, 0.99) / 1000.0;
    let vis_p99 = quantile(&vis_sorted, 0.99) / 1000.0;
    let timeout_ratio = if claim_total > 0 {
        timeouts as f64 / claim_total as f64
    } else {
        0.0
    };
    let snap_success = if snap_total > 0 {
        snap_ok as f64 / snap_total as f64
    } else {
        0.0
    };
    let startup_s = ctx.startup_max_us.load(Ordering::Relaxed) as f64 / 1_000_000.0;
    let rss = read_rss_peak(opts.rss_pid);
    let build_id = std::env::var("KVS3_BUILD_ID")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| option_env!("KVS3_BUILD_ID").map(|s| s.to_string()))
        .unwrap_or_else(|| "unknown".into());
    let artifact_sha256 = std::env::var("KVS3_ARTIFACT_SHA256")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| option_env!("KVS3_ARTIFACT_SHA256").map(|s| s.to_string()))
        .unwrap_or_else(|| "0".repeat(64));
    let env_id = environment_id();
    let invalid = result_invalid_reasons(
        claim_total,
        claim_ok,
        snap_total,
        snap_ok,
        &build_id,
        &artifact_sha256,
    );
    let valid = invalid.is_empty();
    let asserts = result_asserts(claim_total, claim_ok, snap_total, snap_ok);
    let metric = |v: f64, unit: &str, better: &str, n: u64| json!({"value": v, "unit": unit, "better": better, "n": n});
    let result = json!({
        "schema": "kvs3-result/1",
        "scenario": opts.scenario,
        "gate": opts.gate,
        "path": opts.path,
        "build_id": build_id,
        "artifact_sha256": artifact_sha256,
        "env": env_id,
        "started_at": started_at,
        "warmup_s": 0.0,
        "measure_s": elapsed,
        "valid": valid,
        "invalid": invalid,
        "metrics": {
            "claim_ms_p99": metric(claim_p99, "ms", "lower", claim_sorted.len() as u64),
            "claim_ms_p999": metric(claim_p999, "ms", "lower", claim_sorted.len() as u64),
            "claim_timeout_ratio": metric(timeout_ratio, "ratio", "lower", claim_total),
            "snapshot_success_ratio": metric(snap_success, "ratio", "higher", snap_total),
            "snapshot_ms_p99": metric(snap_p99, "ms", "lower", snap_sorted.len() as u64),
            "delta_visible_ms_p99": metric(vis_p99, "ms", "lower", vis_sorted.len() as u64),
            "rss_bytes_peak": metric(rss as f64, "B", "lower", 1),
            "startup_s": metric(startup_s, "s", "lower", instances.len() as u64),
        },
        "asserts": asserts
    });
    if let Some(out) = opts.out.as_deref() {
        std::fs::write(
            out,
            serde_json::to_string_pretty(&result).unwrap_or_default(),
        )
        .map_err(|e| format!("write {out}: {e}"))?;
    }
    Ok(result)
}

pub fn parse_cli(args: &[String]) -> Result<DriveOpts, String> {
    let mut o = DriveOpts::default();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let val = |i: &mut usize| -> Result<String, String> {
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or_else(|| format!("missing value for {arg}"))
        };
        match arg {
            "--kvcat" | "--target" => o.kvcat = val(&mut i)?,
            "--s3" => o.s3 = val(&mut i)?,
            "--data-bucket" => o.data_bucket = val(&mut i)?,
            "--ns" => o.ns = val(&mut i)?,
            "--seed" => o.seed = val(&mut i)?,
            "--instances" => {
                o.instances = val(&mut i)?
                    .parse()
                    .map_err(|_| "bad --instances".to_string())?
            }
            "--duration-s" | "--seconds" => {
                o.duration_s = val(&mut i)?
                    .parse()
                    .map_err(|_| "bad --duration-s".to_string())?
            }
            "--scale" => {
                o.scale = val(&mut i)?
                    .parse()
                    .map_err(|_| "bad --scale".to_string())?
            }
            "--heartbeat-hz" => {
                o.heartbeat_hz = val(&mut i)?
                    .parse()
                    .map_err(|_| "bad --heartbeat-hz".to_string())?
            }
            "--capacity" => {
                o.capacity = val(&mut i)?
                    .parse()
                    .map_err(|_| "bad --capacity".to_string())?
            }
            "--start" => {
                o.start = val(&mut i)?
                    .parse()
                    .map_err(|_| "bad --start".to_string())?
            }
            "--token" => o.token = Some(val(&mut i)?),
            "--out" => o.out = Some(val(&mut i)?),
            "--rss-pid" => {
                o.rss_pid = Some(
                    val(&mut i)?
                        .parse()
                        .map_err(|_| "bad --rss-pid".to_string())?,
                )
            }
            "--scenario" => o.scenario = val(&mut i)?,
            "--gate" => o.gate = val(&mut i)?,
            "--path" => o.path = val(&mut i)?,
            other => return Err(format!("unknown argument {other}")),
        }
        i += 1;
    }
    Ok(o)
}

pub fn run_cli(args: &[String]) -> i32 {
    let opts = match parse_cli(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("drive: {e}");
            return 2;
        }
    };
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("drive: runtime: {e}");
            return 2;
        }
    };
    match rt.block_on(run(opts)) {
        Ok(v) => {
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            let valid = v.get("valid").and_then(|x| x.as_bool()).unwrap_or(false);
            let asserts_ok = v
                .get("asserts")
                .and_then(|x| x.as_array())
                .map(|arr| {
                    arr.iter()
                        .all(|a| a.get("pass").and_then(|p| p.as_bool()).unwrap_or(false))
                })
                .unwrap_or(true);
            if valid && asserts_ok {
                0
            } else {
                1
            }
        }
        Err(e) => {
            eprintln!("drive: {e}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_quantiles_microseconds() {
        let xs: Vec<u32> = (1..=1000).collect();
        assert_eq!(quantile(&xs, 0.99), 990.0);
        assert_eq!(quantile(&xs, 0.999), 999.0);
        assert_eq!(quantile(&[], 0.99), 0.0);
        assert_eq!(quantile(&[7], 0.99), 7.0);
    }

    #[test]
    fn utc_formatting() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc(1_700_000_000), "2023-11-14T22:13:20Z");
    }

    #[test]
    fn dead_kvcat_run_is_invalid_and_asserts_fail() {
        let build = "a".repeat(40);
        let artifact = "b".repeat(64);
        let dead = result_invalid_reasons(100, 0, 4, 0, &build, &artifact);
        assert!(
            dead.contains(&"no_successful_claims".to_string()),
            "{dead:?}"
        );
        assert!(
            dead.contains(&"snapshot_success_ratio<0.99".to_string()),
            "{dead:?}"
        );
        let asserts = result_asserts(100, 0, 4, 0);
        assert_eq!(asserts.len(), 3);
        assert_eq!(asserts[1]["pass"], json!(false));
        assert_eq!(asserts[2]["pass"], json!(false));

        assert!(result_invalid_reasons(100, 100, 4, 4, &build, &artifact).is_empty());
        let good = result_asserts(100, 100, 4, 4);
        assert!(good.iter().all(|a| a["pass"] == json!(true)));
    }

    #[test]
    fn zero_volume_and_missing_artifact_fields_are_invalid() {
        let reasons = result_invalid_reasons(0, 0, 0, 0, "unknown", &"0".repeat(64));
        for want in [
            "missing_build_id",
            "missing_artifact_sha256",
            "no_claim_samples",
            "no_successful_claims",
            "no_snapshot_samples",
        ] {
            assert!(reasons.contains(&want.to_string()), "{reasons:?}");
        }
        let bad = result_invalid_reasons(1, 1, 1, 1, &"a".repeat(40), "xyz");
        assert!(
            bad.contains(&"invalid_artifact_sha256".to_string()),
            "{bad:?}"
        );
    }

    #[test]
    fn environment_id_is_populated() {
        let env = environment_id();
        assert_eq!(env.len(), 16, "{env}");
        assert!(env.chars().all(|c| c.is_ascii_hexdigit()), "{env}");
        #[cfg(target_os = "linux")]
        assert_ne!(env, "0000000000000000");
    }
}
