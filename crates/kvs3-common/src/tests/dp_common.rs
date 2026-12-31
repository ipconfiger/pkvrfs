use crate::clock::{set_test_now, set_test_now_ms};
use crate::s3::endpoints::{EndpointSet, EpEvent, EpState, Mode, ProbeErr, Prober, Timing};
use crate::s3::memory::MemoryStore;
use crate::s3::row_get::{recv_body, GetFail, RowSink, SocketHint, Watch, CHUNK, LOWAT};
use crate::xxh3::{select_kernel, xxh3_row, Kernel, RowXxh3};
use async_trait::async_trait;
use std::sync::{Arc, Mutex};

struct NeverProber;
#[async_trait]
impl Prober for NeverProber {
    async fn probe(&self, _authority: &str, _get: bool) -> Result<u16, ProbeErr> {
        Err(ProbeErr::NoReply)
    }
}

fn eps(n: usize) -> Vec<String> {
    (0..n)
        .map(|i| format!("http://127.0.0.1:{}", 9000 + i))
        .collect()
}

#[test]
fn dp06_u2_pick_least_inflight_avoid_and_all_ejected() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let ev2 = events.clone();
    let set = EndpointSet::with_timing(
        &eps(2),
        Mode::On,
        Arc::new(NeverProber),
        Box::new(move |e| ev2.lock().unwrap().push(e)),
        Timing::design(),
        false,
    );
    let l0 = set.pick(None).unwrap();
    let i0 = l0.index();
    assert_eq!(set.eps_inflight_for_test(i0), 1);
    let l1 = set.pick(None).unwrap();
    assert_ne!(l1.index(), i0);
    // avoid forces the other endpoint.
    let l2 = set.pick(Some(i0)).unwrap();
    assert_ne!(l2.index(), i0);
    drop((l0, l1, l2));
    assert_eq!(set.eps_inflight_for_test(0), 0);
    // All ejected -> None.
    for _ in 0..10 {
        set.on_status(0, 500, 100);
        set.on_status(1, 500, 100);
    }
    assert_eq!(set.state(0), EpState::Ejected);
    assert_eq!(set.state(1), EpState::Ejected);
    assert!(set.all_down());
    assert!(set.pick(None).is_none());
    // Recovery requires two consecutive probe successes.
    assert!(!set.on_recovery_probe(0, true));
    assert_eq!(set.state(0), EpState::Ejected);
    assert!(set.on_recovery_probe(0, true));
    assert_eq!(set.state(0), EpState::Healthy);
    assert!(!set.all_down());
    // Eject generation monotonic.
    let g0 = set.eject_gen_for_test(0);
    let _ = set.pick(None);
    for _ in 0..10 {
        set.on_status(0, 502, 200);
    }
    assert_eq!(set.eject_gen_for_test(0), g0 + 1);
    let evs = events.lock().unwrap();
    assert!(evs.iter().any(|e| matches!(e, EpEvent::Ejected(0))));
    assert!(evs.iter().any(|e| matches!(e, EpEvent::AllDown)));
    assert!(evs.iter().any(|e| matches!(e, EpEvent::Recovered(0))));
}

#[test]
fn dp06_u1_connect_and_first_byte_rules() {
    let set = EndpointSet::with_timing(
        &eps(2),
        Mode::On,
        Arc::new(NeverProber),
        Box::new(|_| {}),
        Timing::design(),
        false,
    );
    // Timeout connect only counts when endpoint silent >= 400 ms.
    set.on_rx(0, 800);
    set.on_connect_fail(0, 1000, false);
    set.on_connect_fail(0, 1001, false);
    set.on_connect_fail(0, 1002, false);
    assert_eq!(set.state(0), EpState::Healthy);
    // Silent >= 400 ms: now the timeouts count.
    set.on_connect_fail(0, 1200, false);
    set.on_connect_fail(0, 1200, false);
    set.on_connect_fail(0, 1200, false);
    assert_eq!(set.state(0), EpState::Ejected);
    // Refused counts immediately; 3 needed.
    set.on_recovery_probe(1, true);
    set.on_connect_fail(1, 1000, true);
    set.on_connect_fail(1, 1000, true);
    assert_eq!(set.state(1), EpState::Healthy);
    set.on_connect_fail(1, 1000, true);
    assert_eq!(set.state(1), EpState::Ejected);
    // First-byte rule: recover endpoint 1 first, then two no-first-byte with
    // 400 ms silence.
    assert!(!set.on_recovery_probe(1, true));
    assert!(set.on_recovery_probe(1, true));
    assert_eq!(set.state(1), EpState::Healthy);
    set.on_no_first_byte(1, 500, 900);
    assert_eq!(set.state(1), EpState::Healthy);
    // Another request received bytes meanwhile -> resets streak.
    set.on_rx(1, 600);
    set.on_no_first_byte(1, 650, 1100);
    assert_eq!(set.state(1), EpState::Healthy);
    set.on_no_first_byte(1, 650, 1200);
    assert_eq!(set.state(1), EpState::Ejected);
}

#[test]
fn dp06_observe_counts_would_eject_and_pick_round_robin() {
    let set = EndpointSet::with_timing(
        &eps(2),
        Mode::Observe,
        Arc::new(NeverProber),
        Box::new(|_| {}),
        Timing::design(),
        false,
    );
    for _ in 0..10 {
        set.on_status(0, 500, 100);
    }
    assert_eq!(set.would_eject(), 1);
    assert_eq!(set.state(0), EpState::Healthy);
    let a = set.pick(None).unwrap().index();
    let b = set.pick(None).unwrap().index();
    assert_ne!(a, b);
}

#[test]
fn dp06_off_mode_never_ejects() {
    let set = EndpointSet::with_timing(
        &eps(1),
        Mode::Off,
        Arc::new(NeverProber),
        Box::new(|_| {}),
        Timing::design(),
        false,
    );
    for _ in 0..20 {
        set.on_status(0, 500, 100);
    }
    assert_eq!(set.state(0), EpState::Healthy);
    assert!(set.pick(None).is_some());
}

#[test]
fn dp13_u1_golden_vectors_and_incremental_chunks() {
    // Input generation from the design: byte i = (g>>56), g = g * 11400714785074694797 (after first).
    let gen = |len: usize| -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        let mut g: u64 = 2654435761;
        for _ in 0..len {
            out.push((g >> 56) as u8);
            g = g.wrapping_mul(11400714785074694797);
        }
        out
    };
    for (len, expect) in [
        (403usize, 0xcdeb_804d_65c6_dea4u64),
        (512, 0x617e_4959_9013_cb6b),
        (2048, 0xdd59_e2c3_a5f0_38e0),
        (2240, 0x6e73_a905_39cf_2948),
        (2367, 0xcb37_aeb9_e5d3_61ed),
    ] {
        let data = gen(len);
        assert_eq!(xxh3_row(&data), expect, "len {len}");
        assert_eq!(xxhash_rust::xxh3::xxh3_64(&data), expect);
    }
    // Random lengths + arbitrary chunk splits must equal the reference for both kernels.
    let mut seed = 7u64;
    for len in [
        0usize, 1, 16, 128, 240, 241, 256, 512, 1024, 1025, 2048, 4200,
    ] {
        let data: Vec<u8> = (0..len)
            .map(|_| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                (seed >> 33) as u8
            })
            .collect();
        let reference = xxhash_rust::xxh3::xxh3_64(&data);
        let mut kernels = vec![Kernel::Portable];
        if crate::xxh3::avx2_available() {
            kernels.push(Kernel::Avx2);
        }
        for k in kernels {
            let mut h = RowXxh3::with_kernel(len, k);
            let mut filled = 0usize;
            while filled < len {
                filled = (filled + 37).min(len);
                h.advance(&data, filled);
            }
            assert_eq!(h.finish(&data), reference, "len {len} kernel {k:?}");
        }
    }
}

struct MemStream {
    data: Vec<u8>,
    pos: usize,
    step: usize,
    lowat: Arc<Mutex<Vec<usize>>>,
}

impl tokio::io::AsyncRead for MemStream {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let n = (self.data.len() - self.pos)
            .min(buf.remaining())
            .min(self.step);
        buf.put_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        std::task::Poll::Ready(Ok(()))
    }
}

impl SocketHint for MemStream {
    fn set_rcv_lowat(&self, n: usize) -> Result<(), crate::s3::row_get::LowatError> {
        self.lowat.lock().unwrap().push(n);
        Ok(())
    }
    fn rcv_lowat(&self) -> usize {
        *self.lowat.lock().unwrap().last().unwrap_or(&1)
    }
}

#[tokio::test]
async fn dp12_u1_recv_body_chunks_hashes_and_resets_lowat() {
    let row = vec![7u8; 600 * 1024];
    let mut dst = vec![0u8; row.len()];
    let lowats = Arc::new(Mutex::new(Vec::new()));
    let mut s = MemStream {
        data: row.clone(),
        pos: 0,
        step: 3000,
        lowat: lowats.clone(),
    };
    let mut sink = RowSink::new(&mut dst, row.len());
    let mut watch = Watch::new(0, 5000, 800, None, true);
    let r = recv_body(&mut s, &mut sink, row.len(), &mut watch, true).await;
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(sink.filled(), row.len());
    let mut hex = [0u8; 16];
    hex.copy_from_slice(format!("{:016x}", xxh3_row(&row)).as_bytes());
    sink.ident = Some(crate::s3::row_get::Ident {
        etag: "e".into(),
        xxh3: hex,
        mac2: None,
    });
    sink.finish().unwrap();
    assert_eq!(dst, row);
    let calls = lowats.lock().unwrap();
    assert_eq!(*calls.last().unwrap(), 1, "lowat must be reset to 1");
    assert!(calls.iter().any(|&v| v == LOWAT.min(row.len())));
    let _ = CHUNK;
}

#[tokio::test]
async fn dp05_u1_row_sink_resume_keeps_bytes_and_hash() {
    let row: Vec<u8> = (0..4096).map(|i| (i * 13) as u8).collect();
    let mut dst = vec![0u8; row.len()];
    let mut sink = RowSink::new(&mut dst, row.len());
    // First attempt receives 1900 bytes then resets.
    sink.dst[..1900].copy_from_slice(&row[..1900]);
    sink.advance(1900).unwrap();
    assert_eq!(sink.filled(), 1900);
    // Resume appends the rest.
    sink.dst[1900..].copy_from_slice(&row[1900..]);
    sink.advance(row.len() - 1900).unwrap();
    assert_eq!(sink.filled(), row.len());
    // Set expected digest through a fresh sink finalize check (header absent -> protocol).
    assert!(matches!(sink.finish(), Err(GetFail::Protocol(_))));
    // A sink with no bytes reports Truncated on finish.
    let mut dst2 = vec![0u8; 8];
    let mut s2 = RowSink::new(&mut dst2, 8);
    assert!(matches!(s2.finish(), Err(GetFail::Truncated { got: 0 })));
}

#[tokio::test]
async fn c064_shared_clock_idle_probe_ejects_silent_endpoint() {
    // Virtual clock starts at 10_000 ms; endpoint timestamps are in the same
    // domain. A NoReply probe must eventually eject the silent endpoint.
    let _guard = set_test_now_ms(10_000);
    let set = EndpointSet::with_timing(
        &eps(1),
        Mode::On,
        Arc::new(NeverProber),
        Box::new(|_| {}),
        Timing::design(),
        false,
    );
    set.on_idle(0, 10_000, 10_000, true);
    assert_eq!(set.state(0), EpState::Suspect);
    // Advance virtual time past dead_after_ms while the probe waits.
    let adv = tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        set_test_now(10_450);
    });
    tokio::time::sleep(std::time::Duration::from_millis(520)).await;
    adv.await.unwrap();
    assert_eq!(set.state(0), EpState::Ejected);
    // Silence was computed against the shared clock, so Congested on a later
    // alive probe is also observable.
    let set2 = EndpointSet::with_timing(
        &eps(1),
        Mode::On,
        Arc::new(AlwaysProber),
        Box::new(|_| {}),
        Timing::design(),
        false,
    );
    set2.on_rx(0, 100_000);
    set_test_now(100_500);
    set2.on_idle(0, 100_000, 100_000, true);
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    assert_eq!(set2.congested_total(), 1);
}

struct AlwaysProber;
#[async_trait]
impl Prober for AlwaysProber {
    async fn probe(&self, _authority: &str, _get: bool) -> Result<u16, ProbeErr> {
        Ok(200)
    }
}

#[test]
fn dp06_status_rules_reset_on_success_and_503_congestion() {
    let set = EndpointSet::with_timing(
        &eps(1),
        Mode::On,
        Arc::new(NeverProber),
        Box::new(|_| {}),
        Timing::design(),
        false,
    );
    for _ in 0..9 {
        set.on_status(0, 500, 100);
    }
    assert_eq!(set.state(0), EpState::Healthy);
    set.on_status(0, 200, 100);
    for _ in 0..9 {
        set.on_status(0, 504, 100);
    }
    assert_eq!(set.state(0), EpState::Healthy);
    set.on_status(0, 503, 100);
    assert_eq!(set.congested_total(), 1);
}

#[test]
fn dp13_kernel_forced_env_parsing() {
    // select_kernel must return a valid kernel regardless of environment.
    let k = select_kernel();
    assert!(matches!(k, Kernel::Avx2 | Kernel::Portable));
    // C079: with_kernel(Avx2) must not retain an unavailable AVX2 kernel.
    let h = RowXxh3::with_kernel(1024, Kernel::Avx2);
    if crate::xxh3::avx2_available() {
        assert_eq!(h.kernel(), Kernel::Avx2);
    } else {
        assert_eq!(h.kernel(), Kernel::Portable);
    }
}

async fn spawn_put_stub(
    status: u16,
    extra_headers: Vec<(String, String)>,
    body: Vec<u8>,
    delay_ms: u64,
) -> (String, Arc<Mutex<Vec<(String, String)>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    tokio::spawn(async move {
        if let Ok((mut s, _)) = listener.accept().await {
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
            let text = String::from_utf8_lossy(&buf);
            let mut headers = Vec::new();
            for l in text.split("\r\n").skip(1) {
                if l.is_empty() {
                    break;
                }
                if let Some((k, v)) = l.split_once(':') {
                    headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
                }
            }
            *seen2.lock().unwrap() = headers;
            if delay_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            }
            let mut head = format!(
                "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n",
                body.len()
            );
            for (k, v) in &extra_headers {
                head.push_str(&format!("{k}: {v}\r\n"));
            }
            head.push_str("\r\n");
            let _ = s.write_all(head.as_bytes()).await;
            let _ = s.write_all(&body).await;
        }
    });
    (format!("http://{addr}"), seen)
}

fn stub_has_header(seen: &Mutex<Vec<(String, String)>>, key: &str, val: Option<&str>) -> bool {
    let h = seen.lock().unwrap();
    h.iter()
        .any(|(k, v)| k == key && val.map(|x| x == v).unwrap_or(true))
}

fn cond_store(url: &str) -> crate::s3::http1::S3Store {
    use crate::s3::http1::{HttpConfig, S3Store};
    use crate::s3::sigv4::Credentials;
    use std::time::Duration;
    let hc = HttpConfig {
        connect_timeout: Duration::from_millis(500),
        read_timeout: Duration::from_secs(6),
        ..Default::default()
    };
    S3Store::with_http_config(
        vec![url.to_string()],
        "b",
        "us-east-1",
        Credentials {
            access_key_id: "ak".into(),
            secret_access_key: "sk".into(),
            session_token: None,
        },
        hc,
    )
}

#[tokio::test]
async fn av02_u2_cond_put_mapping_headers_and_timeout() {
    use crate::s3::{CallOpts, CondPut, ObjectStore, StoreError};
    let meta = std::collections::BTreeMap::new();
    let opts = CallOpts::default();

    // put_if_absent sends If-None-Match: * and maps 200+ETag -> Written.
    let (url, seen) = spawn_put_stub(200, vec![("ETag".into(), "\"e1\"".into())], vec![], 0).await;
    let s = cond_store(&url);
    assert_eq!(
        s.put_if_absent("b", "k", b"v", &meta, &opts).await.unwrap(),
        CondPut::Written {
            etag: "\"e1\"".into()
        }
    );
    assert!(stub_has_header(&seen, "if-none-match", Some("*")));
    assert!(!stub_has_header(&seen, "if-match", None));

    // put_if_match sends If-Match and maps 412 -> Conflict.
    let (url, seen) = spawn_put_stub(412, vec![], vec![], 0).await;
    let s = cond_store(&url);
    assert_eq!(
        s.put_if_match("b", "k", b"v", &meta, "\"e1\"", &opts)
            .await
            .unwrap(),
        CondPut::Conflict
    );
    assert!(stub_has_header(&seen, "if-match", Some("\"e1\"")));
    assert!(!stub_has_header(&seen, "if-none-match", None));

    // 200 without ETag is unknown, not Written.
    let (url, _) = spawn_put_stub(200, vec![], vec![], 0).await;
    let s = cond_store(&url);
    assert!(matches!(
        s.put_if_absent("b", "k", b"v", &meta, &opts).await,
        Err(StoreError::Status { .. })
    ));

    // If-Match 404 NoSuchKey -> Missing; NoSuchBucket -> Err.
    let (url, _) = spawn_put_stub(
        404,
        vec![],
        b"<Error><Code>NoSuchKey</Code></Error>".to_vec(),
        0,
    )
    .await;
    let s = cond_store(&url);
    assert_eq!(
        s.put_if_match("b", "k", b"v", &meta, "\"e1\"", &opts)
            .await
            .unwrap(),
        CondPut::Missing
    );
    let (url, _) = spawn_put_stub(
        404,
        vec![],
        b"<Error><Code>NoSuchBucket</Code></Error>".to_vec(),
        0,
    )
    .await;
    let s = cond_store(&url);
    assert!(matches!(
        s.put_if_match("b", "k", b"v", &meta, "\"e1\"", &opts).await,
        Err(StoreError::Status { status: 404, .. })
    ));

    // 501 / NotImplemented -> Unsupported; 409 -> Status error.
    let (url, _) = spawn_put_stub(501, vec![], vec![], 0).await;
    let s = cond_store(&url);
    assert!(matches!(
        s.put_if_absent("b", "k", b"v", &meta, &opts).await,
        Err(StoreError::Unsupported(_))
    ));
    let (url, _) = spawn_put_stub(
        400,
        vec![],
        b"<Error><Code>NotImplemented</Code></Error>".to_vec(),
        0,
    )
    .await;
    let s = cond_store(&url);
    assert!(matches!(
        s.put_if_match("b", "k", b"v", &meta, "\"e1\"", &opts).await,
        Err(StoreError::Unsupported(_))
    ));
    let (url, _) = spawn_put_stub(
        409,
        vec![],
        b"<Error><Code>Conflict</Code></Error>".to_vec(),
        0,
    )
    .await;
    let s = cond_store(&url);
    assert!(matches!(
        s.put_if_match("b", "k", b"v", &meta, "\"e1\"", &opts).await,
        Err(StoreError::Status { status: 409, .. })
    ));

    // Per-call timeout is honored (3s response, 1.5s CallOpts).
    let (url, _) = spawn_put_stub(200, vec![("ETag".into(), "\"e1\"".into())], vec![], 3000).await;
    let s = cond_store(&url);
    let o = CallOpts {
        timeout: Some(std::time::Duration::from_millis(1500)),
        ..CallOpts::default()
    };
    let t0 = std::time::Instant::now();
    let r = s.put_if_absent("b", "k", b"v", &meta, &o).await;
    assert!(r.is_err());
    assert!(t0.elapsed() >= std::time::Duration::from_millis(1200));
    assert!(t0.elapsed() < std::time::Duration::from_millis(2500));
}

#[tokio::test]
async fn c065_observe_idle_probe_counts_would_eject_and_congested() {
    let _guard = set_test_now_ms(10_000);
    let set = EndpointSet::with_timing(
        &eps(1),
        Mode::Observe,
        Arc::new(NeverProber),
        Box::new(|_| {}),
        Timing::design(),
        false,
    );
    set.on_idle(0, 10_000, 10_000, true);
    let adv = tokio::spawn(async {
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        set_test_now(10_500);
    });
    tokio::time::sleep(std::time::Duration::from_millis(520)).await;
    adv.await.unwrap();
    assert_eq!(set.would_eject(), 1);
    assert_eq!(set.state(0), EpState::Healthy);

    struct Prober503;
    #[async_trait]
    impl Prober for Prober503 {
        async fn probe(&self, _authority: &str, _get: bool) -> Result<u16, ProbeErr> {
            Ok(503)
        }
    }
    let set2 = EndpointSet::with_timing(
        &eps(1),
        Mode::Observe,
        Arc::new(Prober503),
        Box::new(|_| {}),
        Timing::design(),
        false,
    );
    set2.on_rx(0, 10_000);
    set_test_now(10_500);
    set2.on_idle(0, 10_000, 10_000, true);
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    assert_eq!(set2.congested_total(), 1);
    assert_eq!(set2.state(0), EpState::Healthy);
}

#[test]
fn c066_on_status_resets_connect_fails() {
    let set = EndpointSet::with_timing(
        &eps(1),
        Mode::On,
        Arc::new(NeverProber),
        Box::new(|_| {}),
        Timing::design(),
        false,
    );
    set.on_rx(0, 1000);
    set.on_connect_fail(0, 1500, false);
    set.on_connect_fail(0, 1500, false);
    set.on_status(0, 200, 1600);
    set.on_connect_fail(0, 2100, false);
    assert_eq!(set.state(0), EpState::Healthy);
    assert!(set.eps_connect_fails_for_test(0) <= 1);
}

#[tokio::test]
async fn c067_default_put_conditional_is_unsupported_and_memory_store_is_atomic() {
    use crate::s3::{CondPut, ObjectStore, StoreError};
    struct Bare(Arc<MemoryStore>);
    #[async_trait]
    impl ObjectStore for Bare {
        async fn get(&self, b: &str, k: &str) -> Result<crate::s3::GetObject, StoreError> {
            self.0.get(b, k).await
        }
        async fn put(
            &self,
            b: &str,
            k: &str,
            body: &[u8],
            meta: &std::collections::BTreeMap<String, String>,
        ) -> Result<crate::s3::PutObjectResult, StoreError> {
            self.0.put(b, k, body, meta).await
        }
        async fn head(&self, b: &str, k: &str) -> Result<crate::s3::GetObject, StoreError> {
            self.0.head(b, k).await
        }
        async fn delete_objects(
            &self,
            b: &str,
            keys: &[String],
        ) -> Result<crate::s3::DeleteResult, StoreError> {
            self.0.delete_objects(b, keys).await
        }
        async fn list(
            &self,
            b: &str,
            prefix: Option<&str>,
            max: Option<u32>,
            token: Option<&str>,
        ) -> Result<crate::s3::ListResult, StoreError> {
            self.0.list(b, prefix, max, token).await
        }
    }
    let mem = Arc::new(MemoryStore::new());
    let bare = Bare(mem.clone());
    let meta = std::collections::BTreeMap::new();
    assert!(matches!(
        bare.put_conditional("b", "k", b"v", &meta, None).await,
        Err(StoreError::Unsupported(_))
    ));
    assert!(mem.get_sync("b", "k").is_none());
    assert!(matches!(
        bare.put_if_absent("b", "k", b"v", &meta, &Default::default())
            .await,
        Err(StoreError::Unsupported(_))
    ));
    // MemoryStore conditional put is atomic and honors preconditions.
    let s = Arc::new(MemoryStore::new());
    let mut hs = Vec::new();
    for i in 0..8u8 {
        let s = s.clone();
        let meta = meta.clone();
        hs.push(tokio::spawn(async move {
            s.put_if_absent("b", "race", &[i], &meta, &Default::default())
                .await
                .unwrap()
        }));
    }
    let mut winners = 0;
    let mut conflicts = 0;
    for h in hs {
        match h.await.unwrap() {
            CondPut::Written { .. } => winners += 1,
            CondPut::Conflict => conflicts += 1,
            CondPut::Missing => panic!("unexpected missing"),
        }
    }
    assert_eq!(winners, 1);
    assert_eq!(conflicts, 7);
}

#[tokio::test]
async fn c071_lowat_reset_failure_is_detected_and_reported() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct FailingReset {
        data: Vec<u8>,
        pos: usize,
        lowat: AtomicUsize,
    }
    impl tokio::io::AsyncRead for FailingReset {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            let n = (self.data.len() - self.pos).min(buf.remaining()).min(64);
            if n > 0 {
                let start = self.pos;
                buf.put_slice(&self.data[start..start + n]);
                self.pos += n;
            }
            std::task::Poll::Ready(Ok(()))
        }
    }
    impl SocketHint for FailingReset {
        fn set_rcv_lowat(&self, n: usize) -> Result<(), crate::s3::row_get::LowatError> {
            if n == 1 {
                Err(crate::s3::row_get::LowatError)
            } else {
                self.lowat.store(n, Ordering::Relaxed);
                Ok(())
            }
        }
        fn rcv_lowat(&self) -> usize {
            self.lowat.load(Ordering::Relaxed)
        }
    }
    let row = vec![5u8; 128];
    let mut dst = vec![0u8; row.len()];
    let mut s = FailingReset {
        data: row.clone(),
        pos: 0,
        lowat: AtomicUsize::new(1),
    };
    let mut sink = RowSink::new(&mut dst, row.len());
    let mut watch = Watch::new(0, 5000, 800, None, true);
    let r = recv_body(&mut s, &mut sink, row.len(), &mut watch, true).await;
    assert!(r.is_ok(), "{r:?}");
    assert_eq!(sink.filled(), row.len());
    assert_eq!(sink.take_lowat_leaks(), 1);
    assert_ne!(s.rcv_lowat(), 1);
    assert!(sink.take_rx_wakeups() >= 1);
    // Healthy mock reports no leak and resets to 1.
    let lowats = Arc::new(Mutex::new(Vec::new()));
    let mut s2 = MemStream {
        data: row.clone(),
        pos: 0,
        step: 32,
        lowat: lowats.clone(),
    };
    let mut dst2 = vec![0u8; row.len()];
    let mut sink2 = RowSink::new(&mut dst2, row.len());
    let mut watch2 = Watch::new(0, 5000, 800, None, true);
    recv_body(&mut s2, &mut sink2, row.len(), &mut watch2, true)
        .await
        .unwrap();
    assert_eq!(sink2.take_lowat_leaks(), 0);
    assert_eq!(*lowats.lock().unwrap().last().unwrap(), 1);
}
