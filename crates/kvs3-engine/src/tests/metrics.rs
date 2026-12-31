use super::*;

#[test]
fn counters() {
    let m = EngineMetrics::default();
    m.verify_fail("len");
    m.verify_fail("len");
    m.verify_fail("xxh3");
    assert_eq!(m.verify_fail_count("len"), 2);
    assert_eq!(m.verify_fail_count("xxh3"), 1);
    assert_eq!(m.verify_fail_count("none"), 0);
    assert_eq!(m.total_verify_fail(), 3);
    m.add_get_bytes(5);
    m.add_put_bytes(7);
    m.add_zero_copy_get(11);
    assert_eq!(m.zero_copy_objects.load(Ordering::Relaxed), 1);
    assert_eq!(m.zero_copy_bytes.load(Ordering::Relaxed), 11);
    assert_eq!(m.bytes_get.load(Ordering::Relaxed), 5);
    assert_eq!(m.bytes_put.load(Ordering::Relaxed), 7);
    assert_eq!(m.absent_ops.load(Ordering::Relaxed), 0);
    assert_eq!(m.config_error_count(), 0);
    m.config_error();
    m.config_error();
    assert_eq!(m.config_error_count(), 2);
    m.dropped_publish(3);
    assert_eq!(m.dropped_publishes.load(Ordering::Relaxed), 3);
    m.dropped_publish_stale_ns(2);
    m.dropped_publish_queue_full(4);
    assert_eq!(m.dropped_publishes.load(Ordering::Relaxed), 3 + 2 + 4);
    assert_eq!(m.dropped_publishes_stale_ns.load(Ordering::Relaxed), 2);
    assert_eq!(m.dropped_publishes_queue_full.load(Ordering::Relaxed), 4);
    m.inc_write_budget_denied();
    m.inc_write_budget_denied();
    m.add_write_budget_refunded(24);
    m.set_write_budget_enforced(true);
    assert_eq!(m.write_budget_denied.load(Ordering::Relaxed), 2);
    assert_eq!(m.write_budget_refunded_bytes.load(Ordering::Relaxed), 24);
    assert_eq!(m.write_budget_enforced.load(Ordering::Relaxed), 1);
    m.set_write_budget_enforced(false);
    assert_eq!(m.write_budget_enforced.load(Ordering::Relaxed), 0);
    m.set_write_durability_temp(true);
    assert_eq!(m.write_durability_temp.load(Ordering::Relaxed), 1);
    m.set_write_durability_temp(false);
    assert_eq!(m.write_durability_temp.load(Ordering::Relaxed), 0);
    m.add_report_access_dropped(2);
    m.add_report_access_dropped(5);
    assert_eq!(m.report_access_dropped.load(Ordering::Relaxed), 7);
    m.add_rdma_get(13);
    m.add_rdma_get(0);
    assert_eq!(m.rdma_get_objects.load(Ordering::Relaxed), 2);
    assert_eq!(m.rdma_get_bytes.load(Ordering::Relaxed), 13);
    m.inc_rdma_fallback();
    m.inc_rdma_decline();
    m.inc_rdma_uncertain();
    m.set_rdma_pending_releases(3);
    m.set_rdma_enabled(true);
    assert_eq!(m.rdma_fallbacks.load(Ordering::Relaxed), 1);
    assert_eq!(m.rdma_declines.load(Ordering::Relaxed), 1);
    assert_eq!(m.rdma_uncertain.load(Ordering::Relaxed), 1);
    assert_eq!(m.rdma_pending_releases.load(Ordering::Relaxed), 3);
    assert_eq!(m.rdma_enabled.load(Ordering::Relaxed), 1);
    m.set_rdma_enabled(false);
    assert_eq!(m.rdma_enabled.load(Ordering::Relaxed), 0);
    m.add_rdma_put(17);
    m.inc_rdma_put_fallback();
    m.inc_rdma_put_decline();
    m.inc_rdma_put_uncertain();
    assert_eq!(m.rdma_put_objects.load(Ordering::Relaxed), 1);
    assert_eq!(m.rdma_put_bytes.load(Ordering::Relaxed), 17);
    assert_eq!(m.rdma_put_fallbacks.load(Ordering::Relaxed), 1);
    assert_eq!(m.rdma_put_declines.load(Ordering::Relaxed), 1);
    assert_eq!(m.rdma_put_uncertain.load(Ordering::Relaxed), 1);
    m.set_rdma_degraded(true);
    assert_eq!(m.rdma_degraded.load(Ordering::Relaxed), 1);
    m.set_rdma_degraded(false);
    assert_eq!(m.rdma_degraded.load(Ordering::Relaxed), 0);
    m.inc_prefetch_request();
    m.inc_prefetch_request();
    m.inc_prefetch_hit();
    m.inc_prefetch_drop();
    m.inc_prefetch_drop();
    m.inc_prefetch_drop();
    assert_eq!(m.prefetch_requests.load(Ordering::Relaxed), 2);
    assert_eq!(m.prefetch_hits.load(Ordering::Relaxed), 1);
    assert_eq!(m.prefetch_drops.load(Ordering::Relaxed), 3);
    m.add_put_segment(3);
    m.add_put_segment(2);
    m.inc_put_seg_fallback();
    m.add_get_segment(4);
    m.add_get_segment(1);
    m.inc_get_seg_range_ignored();
    m.inc_get_seg_map_fail();
    assert_eq!(m.put_seg_objects.load(Ordering::Relaxed), 2);
    assert_eq!(m.put_seg_chunks.load(Ordering::Relaxed), 5);
    assert_eq!(m.put_seg_fallbacks.load(Ordering::Relaxed), 1);
    assert_eq!(m.get_seg_requests.load(Ordering::Relaxed), 2);
    assert_eq!(m.get_seg_chunks.load(Ordering::Relaxed), 5);
    assert_eq!(m.get_seg_range_ignored.load(Ordering::Relaxed), 1);
    assert_eq!(m.get_seg_map_fail.load(Ordering::Relaxed), 1);
    m.add_put_attempt(8);
    m.add_put_attempt(16);
    m.add_put_orphan_bytes(5);
    m.add_put_orphan_bytes(7);
    m.add_put_objects_for_durability("temp", 2);
    m.add_put_objects_for_durability("durable", 3);
    m.add_put_objects_for_durability("other", 1);
    assert_eq!(m.put_attempts.load(Ordering::Relaxed), 2);
    assert_eq!(m.put_attempt_bytes.load(Ordering::Relaxed), 24);
    assert_eq!(m.put_orphan_bytes.load(Ordering::Relaxed), 12);
    assert_eq!(m.put_temp_objects.load(Ordering::Relaxed), 2);
    assert_eq!(m.put_durable_objects.load(Ordering::Relaxed), 4);
}

#[test]
fn c052_register_rejected_emits_one_series_per_reason() {
    let engine = crate::tests::make_engine();
    let inner = engine.inner.clone();
    inner.metrics.inc_register_rejected("bucket");
    inner.metrics.inc_register_rejected("bucket");
    let stats = inner.stats_map();
    assert_eq!(stats.get("register_rejected_total:bucket"), Some(&2.0));
    assert!(!stats.contains_key("register_rejected:bucket"));
}

#[test]
fn c053_c062_metric_descriptors_match_frame_and_samples() {
    use pyo3::types::PyBytesMethods;
    use pyo3::Python;
    crate::tests::ensure_python();
    let engine = crate::tests::make_engine();
    let inner = engine.inner.clone();
    let descs = crate::engine_metric_descs();
    assert!(descs.len() >= 90);
    assert!(descs
        .iter()
        .all(|(n, k, l, h)| !n.is_empty() && !k.is_empty() && !h.is_empty() && !l.contains(':')));
    assert_eq!(descs.len(), crate::ENGINE_METRIC_DESCS.len());
    let mut names: std::collections::BTreeSet<(&str, &str)> = Default::default();
    for (n, k, l, _) in &descs {
        assert!(names.insert((n.as_str(), l.as_str())), "duplicate {n}/{l}");
        assert!(k == "counter" || k == "gauge", "kind {k}");
    }
    inner.metrics.write_rows("exists", 3);
    inner.metrics.inc_register_rejected("ns_id");
    inner.push_sample(0, 0.125);
    Python::with_gil(|py| {
        let f1 = engine.stats_frame(py).unwrap();
        let b1 = f1.as_bytes();
        assert_eq!(b1.len(), 8 + 8 * descs.len());
        let g1 = u64::from_le_bytes(b1[..8].try_into().unwrap());
        let idx_slot = descs.iter().position(|d| d.0 == "slot_conflict").unwrap();
        let v = f64::from_le_bytes(b1[8 + idx_slot * 8..16 + idx_slot * 8].try_into().unwrap());
        assert_eq!(v, 0.0);
        inner.exec.slot_conflict.fetch_add(1, Ordering::Relaxed);
        let f2 = engine.stats_frame(py).unwrap();
        let b2 = f2.as_bytes();
        let g2hdr = u64::from_le_bytes(b2[..8].try_into().unwrap());
        assert!(g2hdr > g1);
        let v2 = f64::from_le_bytes(b2[8 + idx_slot * 8..16 + idx_slot * 8].try_into().unwrap());
        assert_eq!(v2, 1.0);
        // Frames carry cumulative counters (second increment -> 2, no reset).
        inner.exec.slot_conflict.fetch_add(1, Ordering::Relaxed);
        let f3 = engine.stats_frame(py).unwrap();
        let b3 = f3.as_bytes();
        let v3 = f64::from_le_bytes(b3[8 + idx_slot * 8..16 + idx_slot * 8].try_into().unwrap());
        assert_eq!(v3, 2.0);
    });
    let drained = engine.drain_samples();
    assert!(drained
        .iter()
        .any(|(sid, vals)| *sid == 0 && vals.contains(&0.125)));
    // Labeled series map into frame indices via name:value keys.
    let stats = inner.stats_map();
    assert!(stats.contains_key("admit_bandwidth_bytes_per_s:cap"));
    assert!(stats.contains_key("admit_bandwidth_bytes_per_s:grant"));
    assert!(stats.contains_key("admit_bandwidth_bytes_per_s:offer"));
    assert!(stats.contains_key("admit_bandwidth_bytes_per_s:admit"));
    assert!(stats.contains_key("read_permits:granted"));
    assert!(stats.contains_key("read_permits:in_use"));
    assert!(stats.contains_key("read_permits:cwnd"));
    assert!(!stats.contains_key("register_rejected:ns_id"));
}
