//! Opt-in profiling tests (run with --ignored --nocapture). They build
//! synthetic state to measure hot paths without running in normal cargo test.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use kvs3_common::proto::{AbsentReport, FrontierReport, ReportRequest};
use kvs3_common::s3::memory::MemoryStore;

use crate::config::Config;
use crate::gc::gc_tick;
use crate::snapshot::persist_state;
use crate::state::{Class, Durability, Frontier, KvcatState, NsState, Obj, ObjState};

fn profile_n() -> usize {
    std::env::var("KVS3_PROFILE_N")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(100_000)
        .max(1)
}

fn profile_state(n: usize, total_bytes: Option<u64>) -> KvcatState {
    let cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        total_bytes,
        ..Default::default()
    };
    let state = KvcatState::new(cfg, None);
    state.ensure_ns("profile");
    {
        let mut map = state.namespaces.write().unwrap();
        let st: &mut NsState = map.get_mut("profile").unwrap();
        st.objs.reserve(n);
        for i in 0..n {
            let mut xx = [0u8; 8];
            xx.copy_from_slice(&(i as u64).to_le_bytes());
            st.objs.insert(
                format!("key-{i:08}"),
                Obj {
                    len: 100,
                    pos: 0,
                    parent: "-".into(),
                    class: Class::Auto,
                    xxh3: format!("{:016x}", i as u64),
                    t_store: 1,
                    t_access: i as u64,
                    hits: 0,
                    state: ObjState::Present,
                    durability: Durability::Durable,
                    seg: String::new(),
                    seg_off: 0,
                    mac: String::new(),
                },
            );
        }
        st.seq = 1;
        st.rebuild_indexes();
        st.touch(1);
    }
    state
}

#[tokio::test]
#[ignore]
async fn profile_snapshot_build_and_cache_hit() {
    let n = profile_n();
    let state = profile_state(n, None);
    let t0 = Instant::now();
    let cache = state.build_snapshot_cached("profile", 100).await.unwrap();
    let build_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let decoded = kvs3_common::snapfmt::decode_snapshot_bytes(&cache.binary).unwrap();
    assert_eq!(decoded.keys, n as u64);
    assert!(cache.snapshot.is_none());
    let t1 = Instant::now();
    let mut last_ptr: *const u8 = std::ptr::null();
    for i in 0..100 {
        let bytes = state.snapshot_binary("profile", 100 + i).await.unwrap();
        if i == 0 {
            last_ptr = bytes.as_ptr();
        } else {
            assert_eq!(bytes.as_ptr(), last_ptr, "Bytes clone must be O(1)");
        }
    }
    let hit_us = t1.elapsed().as_secs_f64() * 1_000_000.0 / 100.0;
    assert_eq!(last_ptr, cache.binary.as_ptr());
    println!(
        "PROFILE snapshot: n={n} build_ms={build_ms:.2} binary_bytes={} cache_hit_avg_us={hit_us:.2} (Bytes clone shares buffer, no copy)",
        cache.binary.len()
    );
}

#[tokio::test]
#[ignore]
async fn profile_gc_idle_and_eviction() {
    let n = profile_n();
    // total chosen so accounted ratio matches the idle mock usage (0.1).
    let total = (n as u64) * 100 * 5 / 4 * 10;
    let state = profile_state(n, Some(total));
    *state.mock_usage_override.lock().unwrap() = Some(0.10);
    let t0 = Instant::now();
    let idle = gc_tick(&state, 1000).await;
    let idle_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!(
        "PROFILE gc_idle: n={n} ms={idle_ms:.2} tombstoned={} purged={} (short read/write locks, no leaf scan while under lw)",
        idle.tombstoned, idle.purged
    );

    *state.mock_usage_override.lock().unwrap() = Some(0.90);
    let t1 = Instant::now();
    let evict = gc_tick(&state, 2000).await;
    let evict_ms = t1.elapsed().as_secs_f64() * 1000.0;
    println!(
        "PROFILE gc_eviction: n={n} ms={evict_ms:.2} tombstoned={} purged={} (leaf selection + apply_tombstone under namespaces write lock; S3 work outside lock)",
        evict.tombstoned, evict.purged
    );
    assert!(evict.tombstoned > 0);
}

#[tokio::test]
#[ignore]
async fn profile_report_frontier_path() {
    let n = profile_n();
    let state = profile_state(n, None);
    let frontier_n = n;
    {
        let mut map = state.namespaces.write().unwrap();
        let st = map.get_mut("profile").unwrap();
        st.frontier.reserve(frontier_n);
        for i in 0..frontier_n {
            let mut reqs = HashSet::new();
            reqs.insert(format!("r{}", i % 4));
            st.frontier
                .insert(format!("f-{i:08}"), Frontier { reqs, last_ms: 100 });
        }
    }
    let req = ReportRequest {
        instance: String::new(),
        applied_seq: 0,
        access: (0..100).map(|i| format!("key-{i:08}")).collect(),
        absent: vec![AbsentReport {
            key: "missing-key".into(),
            reason: "404".into(),
        }],
        corrupt: vec![],
        frontier: (0..100)
            .map(|i| FrontierReport {
                key: format!("f-{i:08}"),
                req: "r0".into(),
            })
            .collect(),
    };
    let t0 = Instant::now();
    let resp = state.report("profile", &req, 5000);
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(resp.frontier_counts.len(), 100);
    println!(
        "PROFILE report: n={n} frontier_entries={frontier_n} access=100 frontier=100 ms={ms:.2} (no full frontier retain scan in report)"
    );
}

#[tokio::test]
#[ignore]
async fn profile_persist_state_streaming() {
    let n = profile_n();
    let store = Arc::new(MemoryStore::new());
    let cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    let state = Arc::new(KvcatState::new(cfg, Some(store.clone())));
    state.ensure_ns("profile");
    {
        let mut map = state.namespaces.write().unwrap();
        let st = map.get_mut("profile").unwrap();
        st.objs.reserve(n);
        for i in 0..n {
            st.objs.insert(
                format!("key-{i:08}"),
                Obj {
                    len: 100,
                    pos: 0,
                    parent: "-".into(),
                    class: Class::Auto,
                    xxh3: format!("{:016x}", i as u64),
                    t_store: 1,
                    t_access: i as u64,
                    hits: 0,
                    state: ObjState::Present,
                    durability: Durability::Durable,
                    seg: String::new(),
                    seg_off: 0,
                    mac: String::new(),
                },
            );
        }
        st.seq = 1;
        st.rebuild_indexes();
    }
    let t0 = Instant::now();
    persist_state(&state, "profile").await.unwrap();
    let ms = t0.elapsed().as_secs_f64() * 1000.0;
    let body = store
        .get_sync("meta", &crate::snapshot::state_key("kv", "profile"))
        .unwrap()
        .body;
    // Unchanged seq is skipped.
    let t1 = Instant::now();
    persist_state(&state, "profile").await.unwrap();
    let skip_us = t1.elapsed().as_secs_f64() * 1_000_000.0;
    println!(
        "PROFILE persist_state: n={n} ms={ms:.2} compressed_bytes={} skip_unchanged_us={skip_us:.2}",
        body.len()
    );
}
