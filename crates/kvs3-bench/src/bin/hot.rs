//! GP-09 hot-function instruction/allocation workload (EN-10).
//!
//! Usage:
//!   hot <case> <N>      Run `case` N times after preparing all data outside
//!                       the measured loop and print one JSON result object.
//!   hot --list          Print the JSON list of supported cases.
//!   hot --check-tools   Fail closed (exit 78) when valgrind/callgrind is absent.
//!
//! The caller measures instruction counts by running `valgrind --tool=callgrind
//! hot <case> N` and `hot <case> 2N`; `I(totals)` comes from callgrind and the
//! allocation count/bytes from this JSON.  Per-operation values are
//! `(X(2N)-X(N))/N`, cancelling startup and preparation costs.

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("hot requires Linux (callgrind/GP-09 measurement binary)");
    std::process::exit(2);
}

#[cfg(target_os = "linux")]
fn main() {
    hot::main();
}

#[cfg(target_os = "linux")]
mod hot {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    use kvs3_common::fuse16::Fuse16;
    use kvs3_common::key;
    use kvs3_common::proto::{Delta, ObjMeta};
    use kvs3_common::s3::sigv4::{self, Credentials};
    use kvs3_common::snapfmt;
    use kvs3_kvcat::claims::ClaimTable;
    use kvs3_kvcat::dwpd::TokenBucket;
    use kvs3_kvcat::state::NsState;
    use serde_json::{json, Value};

    pub const CASES: &[&str] = &[
        "object_key",
        "key_id",
        "xxh3_256k",
        "sigv4_sign",
        "http_head",
        "presence_2048",
        "delta_apply_4096",
        "budget_grant",
        "completion_poll",
        "snapshot_decode_100k",
        "kvcat_claim_64",
        "kvcat_delta_merge",
    ];

    static ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);
    static ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);

    struct CountingAlloc;

    unsafe impl GlobalAlloc for CountingAlloc {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let p = System.alloc(layout);
            if !p.is_null() {
                ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
                ALLOC_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
            }
            p
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            System.dealloc(ptr, layout);
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            let p = System.alloc_zeroed(layout);
            if !p.is_null() {
                ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
                ALLOC_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
            }
            p
        }

        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            let p = System.realloc(ptr, layout, new_size);
            if !p.is_null() {
                ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
                ALLOC_BYTES.fetch_add(new_size as u64, Ordering::Relaxed);
            }
            p
        }
    }

    #[global_allocator]
    static ALLOC: CountingAlloc = CountingAlloc;

    fn prepared_meta(index: usize) -> ObjMeta {
        let hash = format!("{index:064x}");
        ObjMeta {
            key: format!("kv/0123456789abcdef/00/00/{hash}-g0.kv"),
            len: 1024,
            pos: 0,
            parent: format!("{index:016x}"),
            class: "shared".to_string(),
            xxh3: format!("{index:016x}"),
            durability: String::new(),
            seg: String::new(),
            seg_off: 0,
            mac: String::new(),
        }
    }

    type Workload = Box<dyn FnMut() -> u64>;

    fn build_workload(case: &str) -> Result<Workload, String> {
        match case {
            "object_key" => {
                let ns = "0123456789abcdef".to_string();
                let hash = [0x5au8; 32];
                Ok(Box::new(move || {
                    key::object_key(&ns, &hash, 0)
                        .map(|k| k.len() as u64)
                        .unwrap_or(0)
                }))
            }
            "key_id" => {
                let hash = [0x33u8; 32];
                Ok(Box::new(move || {
                    key::key_id(&hash, 0).map(|k| k.len() as u64).unwrap_or(0)
                }))
            }
            "xxh3_256k" => {
                let buf = vec![0xabu8; 256 * 1024];
                Ok(Box::new(move || xxhash_rust::xxh3::xxh3_64(&buf[..])))
            }
            "sigv4_sign" => {
                let creds = Credentials {
                    access_key_id: "AKIAIOSFODNN7EXAMPLE".to_string(),
                    secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_string(),
                    session_token: None,
                };
                let template: BTreeMap<String, String> = BTreeMap::from([
                    ("host".to_string(), "127.0.0.1:9000".to_string()),
                    (
                        "x-amz-meta-kv-ns".to_string(),
                        "0123456789abcdef".to_string(),
                    ),
                ]);
                let payload_hash = "0".repeat(64);
                Ok(Box::new(move || {
                    let mut h = template.clone();
                    sigv4::sign_request(
                        "GET",
                        "/kv-tier1/kv/0123456789abcdef/00/00/index",
                        "list-type=2&prefix=kv%2F",
                        &mut h,
                        &payload_hash,
                        &creds,
                        "us-east-1",
                        "s3",
                        "20261230T000000Z",
                    );
                    h.get("authorization").map(|v| v.len() as u64).unwrap_or(0)
                }))
            }
            "http_head" => {
                let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 1024\r\nETag: \"abc\"\r\nx-amz-request-id: 1\r\n\r\n".to_vec();
                Ok(Box::new(move || {
                    let mut headers = [httparse::EMPTY_HEADER; 16];
                    let mut resp = httparse::Response::new(&mut headers);
                    let mut sum = 0u64;
                    if let Ok(httparse::Status::Complete(_)) = resp.parse(&raw) {
                        if resp.code == Some(200) {
                            sum += 200;
                        }
                        for h in resp.headers.iter() {
                            sum += h.name.len() as u64 + h.value.len() as u64;
                            if h.name.eq_ignore_ascii_case("content-length") {
                                sum += std::str::from_utf8(h.value)
                                    .ok()
                                    .and_then(|v| v.trim().parse::<u64>().ok())
                                    .unwrap_or(0);
                            }
                        }
                    }
                    sum
                }))
            }
            "presence_2048" => {
                let keys: Vec<Vec<u8>> = (0..2048)
                    .map(|i| format!("kv/0123456789abcdef/00/00/{i:064x}-g0.kv").into_bytes())
                    .collect();
                let filter = Fuse16::build(&keys).map_err(|e| e.to_string())?;
                let mut slot = 0usize;
                Ok(Box::new(move || {
                    let mut hits = 0u64;
                    for _ in 0..64 {
                        if filter.contains(&keys[slot]) {
                            hits += 1;
                        }
                        slot = (slot + 17) % keys.len();
                    }
                    hits
                }))
            }
            "delta_apply_4096" => {
                let metas: Vec<ObjMeta> = (0..4096).map(prepared_meta).collect();
                Ok(Box::new(move || {
                    let mut st = NsState::default();
                    for meta in &metas {
                        st.replay_add_present(meta, 1_000);
                    }
                    st.present_count
                }))
            }
            "budget_grant" => {
                let mut bucket = TokenBucket::new(1_000_000_000.0, 1_000_000_000.0, 0);
                let mut now = 1_000u64;
                Ok(Box::new(move || {
                    now += 1;
                    let mut granted = 0u64;
                    for _ in 0..64 {
                        if bucket.try_take(1024, now) {
                            granted += 1;
                        }
                    }
                    granted
                }))
            }
            "completion_poll" => {
                let keys: Vec<String> = (0..64)
                    .map(|i| format!("0123456789abcdef0123456789abcdef{i:032x}-g0"))
                    .collect();
                let mut table = ClaimTable::new();
                table.grant_full("inst-a", "boot-1", &keys, 60, 1_000, |_| None, 1_000);
                let mut now = 1_001u64;
                Ok(Box::new(move || {
                    now += 1;
                    let mut active = 0u64;
                    for k in &keys {
                        if table.active_claim(k, now) {
                            active += 1;
                        }
                    }
                    active
                }))
            }
            "snapshot_decode_100k" => {
                let keys: Vec<Vec<u8>> = (0..100_000)
                    .map(|i| format!("kv/0123456789abcdef/00/00/{i:064x}-g0.kv").into_bytes())
                    .collect();
                let filter = Fuse16::build(&keys).map_err(|e| e.to_string())?;
                let body = snapfmt::encode_snapshot_binary_parts(
                    "0123456789abcdef",
                    42,
                    keys.len() as u64,
                    1_700_000_000_000,
                    Some(&filter),
                )
                .map_err(|e| e.to_string())?;
                Ok(Box::new(move || {
                    match snapfmt::decode_snapshot_bytes(&body) {
                        Ok(decoded) => decoded.keys + decoded.seq,
                        Err(_) => 0,
                    }
                }))
            }
            "kvcat_claim_64" => {
                let keys: Vec<String> = (0..64)
                    .map(|i| format!("0123456789abcdef0123456789abcdef{i:032x}-g0"))
                    .collect();
                Ok(Box::new(move || {
                    let mut table = ClaimTable::new();
                    let res =
                        table.grant_full("inst-a", "boot-1", &keys, 60, 1_000, |_| None, 1_000);
                    res.iter().filter(|r| **r == "granted").count() as u64
                }))
            }
            "kvcat_delta_merge" => {
                let adds: Vec<ObjMeta> = (0..64).map(prepared_meta).collect();
                let removes: Vec<String> = (64..96).map(|i| prepared_meta(i).key).collect();
                let mut st = NsState::default();
                for meta in &adds {
                    st.replay_add_present(meta, 1_000);
                }
                Ok(Box::new(move || {
                    st.append_delta(adds.clone(), removes.clone());
                    let d = Delta {
                        seq: st.seq,
                        adds: Vec::new(),
                        removes: Vec::new(),
                        tentative: Vec::new(),
                        timeline: 0,
                    };
                    st.replay_log_delta(d);
                    st.log.len() as u64
                }))
            }
            other => Err(format!("unknown hot case: {other}")),
        }
    }

    fn run_case(case: &str, n: u64) -> Result<Value, String> {
        let mut workload = build_workload(case)?;
        let start_count = ALLOC_COUNT.load(Ordering::Relaxed);
        let start_bytes = ALLOC_BYTES.load(Ordering::Relaxed);
        let mut checksum = 0u64;
        for i in 0..n {
            checksum = checksum.wrapping_add(workload()).wrapping_add(i & 0xff);
        }
        let allocs = ALLOC_COUNT
            .load(Ordering::Relaxed)
            .saturating_sub(start_count);
        let alloc_bytes = ALLOC_BYTES
            .load(Ordering::Relaxed)
            .saturating_sub(start_bytes);
        Ok(json!({
            "schema": "kvs3-hot/1",
            "case": case,
            "n": n,
            "allocs": allocs,
            "alloc_bytes": alloc_bytes,
            "checksum": format!("{checksum:016x}"),
        }))
    }

    fn check_tool_version(program: &str) -> Result<(), String> {
        let out = std::process::Command::new(program)
            .arg("--version")
            .output()
            .map_err(|e| format!("{program} not available: {e}"))?;
        if !out.status.success() {
            return Err(format!("{program} --version failed"));
        }
        let version = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if version.is_empty() {
            return Err(format!("{program} reported an empty version"));
        }
        Ok(())
    }

    fn check_tools() -> Result<(), String> {
        check_tool_version("valgrind")
    }

    fn usage() {
        eprintln!(
            "usage: hot <case> <N>\n       hot --list\n       hot --check-tools\n\ncases: {}",
            CASES.join(", ")
        );
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        match args.first().map(String::as_str) {
            Some("--list") => {
                println!("{}", json!(CASES));
            }
            Some("--check-tools") => match check_tools() {
                Ok(()) => {
                    println!("{}", json!({"tools": "ok"}));
                }
                Err(e) => {
                    eprintln!("hot: {e}");
                    std::process::exit(78);
                }
            },
            Some("--help") | Some("-h") | None => {
                usage();
                if args.is_empty() {
                    std::process::exit(2);
                }
            }
            Some(case) => {
                if args.len() != 2 {
                    usage();
                    std::process::exit(2);
                }
                let n = match args[1].parse::<u64>() {
                    Ok(v) if v > 0 => v,
                    _ => {
                        eprintln!("hot: N must be a positive integer");
                        std::process::exit(2);
                    }
                };
                if !CASES.contains(&case) {
                    eprintln!("hot: unknown case {case}");
                    std::process::exit(2);
                }
                match run_case(case, n) {
                    Ok(v) => println!("{v}"),
                    Err(e) => {
                        eprintln!("hot: {e}");
                        std::process::exit(1);
                    }
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn list_and_unknown_case_fail_closed() {
            assert_eq!(CASES.len(), 12);
            assert!(build_workload("no-such-case").is_err());
        }

        #[test]
        fn all_cases_run_and_emit_schema_json() {
            for case in CASES {
                let v = run_case(case, 1).unwrap_or_else(|e| panic!("{case}: {e}"));
                assert_eq!(v["schema"], "kvs3-hot/1", "{case}");
                assert_eq!(v["case"], *case);
                assert_eq!(v["n"], 1);
                assert!(v["allocs"].is_u64(), "{case}: {}", v);
                assert!(v["alloc_bytes"].is_u64(), "{case}: {}", v);
                assert!(v["checksum"].as_str().unwrap().len() == 16, "{case}");
            }
        }

        #[test]
        fn allocation_fields_are_emitted_for_loop() {
            // Counters are process-global and tests may run in parallel, so
            // assert the fields are populated rather than an exact delta.
            let a = run_case("key_id", 1).unwrap();
            assert!(a["allocs"].is_u64(), "{a}");
            assert!(a["alloc_bytes"].is_u64(), "{a}");
            assert_eq!(a["n"], 1);
        }

        #[test]
        fn missing_tool_check_fails_closed() {
            let err = check_tool_version("kvs3-no-such-hot-tool").unwrap_err();
            assert!(err.contains("not available"), "{err}");
        }
    }
}
