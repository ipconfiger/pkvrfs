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
