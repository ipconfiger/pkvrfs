use super::*;
use kvs3_common::ns::Descriptor;
use serde_json::json;

fn state() -> KvcatState {
    let mut cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    cfg.parsed_features.segment_v1_unsafe = true;
    cfg.parsed_features.lease = "off".into();
    KvcatState::new(cfg, None)
}

fn meta(key: &str, parent: &str) -> ObjMeta {
    ObjMeta {
        key: key.into(),
        len: 100,
        pos: 128,
        parent: parent.into(),
        class: "auto".into(),
        xxh3: "aa".into(),
        durability: String::new(),
        seg: String::new(),
        seg_off: 0,
        mac: String::new(),
    }
}

fn heartbeat(ns: &str, read: f64, write: f64, rw: f64, ww: f64) -> HeartbeatRequest {
    HeartbeatRequest {
        ns: ns.into(),
        epoch: None,
        read_demand_bytes_per_s: read,
        write_demand_bytes_per_s: write,
        read_weight: rw,
        write_weight: ww,
        applied_seq: 0,
        ..Default::default()
    }
}

#[test]
fn claim_publish_and_delta() {
    let s = state();
    let r = s.claim("n", "i1", 60, &["k1".into(), "k2".into()], 1000);
    assert_eq!(r, vec!["granted".to_string(), "granted".to_string()]);
    // Other owner sees busy while claim active.
    let r = s.claim("n", "i2", 60, &["k1".into()], 2000);
    assert_eq!(r, vec!["busy".to_string()]);
    assert_eq!(s.metrics.claim_conflicts_total.load(Ordering::Relaxed), 1);
    // Publish by non-owner skipped.
    let (p, sk) = s.publish("n", "i2", &[meta("k1", "-")], 3000);
    assert_eq!((p, sk), (0, 1));
    let (p, sk) = s.publish("n", "i1", &[meta("k1", "-"), meta("k2", "k1")], 3000);
    assert_eq!((p, sk), (2, 0));
    // Idempotent republish.
    let (p, sk) = s.publish("n", "i1", &[meta("k1", "-")], 3100);
    assert_eq!((p, sk), (0, 1));
    // Published key claim returns exists; missing returns granted; tombstoned after removal.
    let r = s.claim("n", "i3", 60, &["k1".into()], 3200);
    assert_eq!(r, vec!["exists".to_string()]);
    // Expired claim allows new owner.
    let r = s.claim("n", "i3", 60, &["k2".into()], 999_999);
    assert_eq!(r, vec!["exists".to_string()]);
    s.claim("n", "i3", 1, &["k3".into()], 1000);
    assert_eq!(
        s.claim("n", "i4", 60, &["k3".into()], 3000),
        vec!["granted".to_string()]
    );
    // No claim allows publish.
    let (p, _) = s.publish("n", "anyone", &[meta("k4", "-")], 4000);
    assert_eq!(p, 1);
    // Delta from 0 contains adds; a multi-object publish emits one seq/delta.
    let d = s.delta("n", 0).unwrap();
    assert_eq!(d.seq, 2);
    assert_eq!(d.adds.len(), 3);
    assert!(d.removes.is_empty());
    let d2 = s.delta("n", 1).unwrap();
    assert_eq!(d2.adds.len(), 1);
    assert_eq!(d2.adds[0].key, "k4");
    // Parent child count.
    let map = s.namespaces.read().unwrap();
    let ns = map.get("n").unwrap();
    assert_eq!(ns.child_count.get("k1").copied(), Some(1));
    assert_eq!(ns.objs["k4"].parent, "-");
}

#[test]
fn delta_tentative_claim_lifecycle_and_bounds() {
    let s = state();
    let now = real_now_ms();
    let keys = vec!["k2".to_string(), "k1".to_string()];
    assert_eq!(
        s.claim("n", "i", 60, &keys, now),
        vec!["granted".to_string(), "granted".to_string()]
    );
    let seq0 = s.namespaces.read().unwrap().get("n").unwrap().seq;
    // since == seq still returns active tentative hints, sorted by key.
    let d = s.delta("n", seq0).unwrap();
    assert_eq!(d.seq, seq0);
    assert!(d.adds.is_empty() && d.removes.is_empty());
    assert_eq!(
        d.tentative
            .iter()
            .map(|t| t.key.as_str())
            .collect::<Vec<_>>(),
        vec!["k1", "k2"]
    );
    assert!(d
        .tentative
        .iter()
        .all(|t| t.ttl_ms > 0 && t.ttl_ms <= 60_000));
    // Polling does not advance seq.
    assert_eq!(s.namespaces.read().unwrap().get("n").unwrap().seq, seq0);
    // Legacy JSON without tentative still deserializes.
    let old: Delta = serde_json::from_str(r#"{"seq":1,"adds":[],"removes":[]}"#).unwrap();
    assert!(old.tentative.is_empty());

    // Publishing k1 removes its tentative hint and emits the add.
    assert_eq!(s.publish("n", "i", &[meta("k1", "-")], now), (1, 0));
    let d2 = s.delta("n", seq0).unwrap();
    assert_eq!(d2.adds.len(), 1);
    assert_eq!(d2.adds[0].key, "k1");
    assert_eq!(
        d2.tentative
            .iter()
            .map(|t| t.key.as_str())
            .collect::<Vec<_>>(),
        vec!["k2"]
    );

    // Releasing the claim removes the tentative hint.
    assert_eq!(s.release_claims("n", "i", &["k2".into()]), 1);
    let d3 = s.delta("n", d2.seq).unwrap();
    assert!(d3.tentative.is_empty());
    assert!(d3.adds.is_empty() && d3.removes.is_empty());

    // Expired claims are not advertised.
    let past = real_now_ms().saturating_sub(120_000);
    assert_eq!(
        s.claim("n", "i", 60, &["k3".into()], past),
        vec!["granted".to_string()]
    );
    assert!(s.delta("n", d3.seq).unwrap().tentative.is_empty());

    // Tentative hints share delta_resync_max_keys as a deterministic bound.
    let s2 = state_with_delta_limit(2);
    let ks = vec!["c".to_string(), "a".to_string(), "b".to_string()];
    assert_eq!(s2.claim("n", "i", 60, &ks, real_now_ms()).len(), 3);
    let d5 = s2.delta("n", 0).unwrap();
    assert_eq!(
        d5.tentative
            .iter()
            .map(|t| t.key.as_str())
            .collect::<Vec<_>>(),
        vec!["a", "b"]
    );
    // No log entries -> tentative-only delta is not a 410.
    let s3 = state_with_delta_limit(1);
    assert_eq!(
        s3.claim("n", "i", 60, &["z".into(), "y".into()], real_now_ms())
            .len(),
        2
    );
    let d6 = s3.delta("n", 0).unwrap();
    assert_eq!(d6.tentative.len(), 1);
    assert_eq!(d6.tentative[0].key, "y");
}

#[test]
fn delta_merges_and_410() {
    let s = state();
    // Insert and remove k1; final should be remove.
    s.claim("n", "i", 60, &["k1".into()], 0);
    s.publish("n", "i", &[meta("k1", "-")], 100);
    s.report(
        "n",
        &ReportRequest {
            absent: vec![AbsentReport {
                key: "k1".into(),
                reason: "404".into(),
            }],
            ..Default::default()
        },
        200,
    );
    let d = s.delta("n", 0).unwrap();
    assert!(d.adds.is_empty());
    assert_eq!(d.removes, vec!["k1".to_string()]);
    // Fill log past retention to trigger 410 for too-old since.
    let mut map = s.namespaces.write().unwrap();
    let ns = map.get_mut("n").unwrap();
    for i in 0..8100 {
        ns.append_delta(vec![], vec![format!("x{i}")]);
    }
    let seq_now = ns.seq;
    drop(map);
    let err = s.delta("n", 0).unwrap_err();
    assert_eq!(err.error, "too_far_behind");
    assert!(err.oldest_seq > 0);
    assert!(s.delta("n", seq_now).unwrap().adds.is_empty());
}

fn state_with_delta_limit(limit: usize) -> KvcatState {
    let cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        delta_resync_max_keys: limit,
        ..Default::default()
    };
    KvcatState::new(cfg, None)
}

#[test]
fn delta_resync_max_keys_guard() {
    assert_eq!(Config::default().delta_resync_max_keys, 100_000);
    assert_eq!(state().cfg.delta_resync_max_keys, 100_000);

    // Merged adds above the limit return 410 too_far_behind.
    let s = state_with_delta_limit(5);
    let keys: Vec<String> = (0..6).map(|i| format!("k{i}")).collect();
    s.claim("n", "i", 60, &keys, 0);
    let metas: Vec<ObjMeta> = keys.iter().map(|k| meta(k, "-")).collect();
    assert_eq!(s.publish("n", "i", &metas, 100).0, 6);
    let err = s.delta("n", 0).unwrap_err();
    assert_eq!(err.error, "too_far_behind");
    assert!(err.oldest_seq > 0);

    // Exactly at the limit still returns the merged delta.
    let s2 = state_with_delta_limit(5);
    let keys2: Vec<String> = (0..5).map(|i| format!("k{i}")).collect();
    s2.claim("n", "i", 60, &keys2, 0);
    let metas2: Vec<ObjMeta> = keys2.iter().map(|k| meta(k, "-")).collect();
    assert_eq!(s2.publish("n", "i", &metas2, 100).0, 5);
    let d = s2.delta("n", 0).unwrap();
    assert_eq!(d.adds.len(), 5);
    assert!(d.removes.is_empty());

    // A single giant retire delta bails out while merging removes rather
    // than building the full final_state first.
    let s3 = state_with_delta_limit(100);
    s3.ensure_ns("n");
    {
        let mut map = s3.namespaces.write().unwrap();
        let st = map.get_mut("n").unwrap();
        let removes: Vec<String> = (0..1000).map(|i| format!("k{i}")).collect();
        st.append_delta(vec![], removes);
    }
    let err = s3.delta("n", 0).unwrap_err();
    assert_eq!(err.error, "too_far_behind");

    // Retire producing one oversized removes delta is rejected...
    let s4 = state_with_delta_limit(5);
    let keys4: Vec<String> = (0..6).map(|i| format!("k{i}")).collect();
    s4.claim("n", "i", 60, &keys4, 0);
    let metas4: Vec<ObjMeta> = keys4.iter().map(|k| meta(k, "-")).collect();
    s4.publish("n", "i", &metas4, 100);
    assert_eq!(s4.retire("n", 200), 6);
    let err = s4.delta("n", 6).unwrap_err();
    assert_eq!(err.error, "too_far_behind");
    // ...while a delta from the current seq (after batched publish + retire)
    // is empty and succeeds.
    let cur_seq = s4.namespaces.read().unwrap()["n"].seq;
    assert!(s4.delta("n", cur_seq).unwrap().removes.is_empty());

    // Small retire delta below the limit is returned normally.
    let s5 = state_with_delta_limit(5);
    let keys5: Vec<String> = (0..4).map(|i| format!("k{i}")).collect();
    s5.claim("n", "i", 60, &keys5, 0);
    let metas5: Vec<ObjMeta> = keys5.iter().map(|k| meta(k, "-")).collect();
    s5.publish("n", "i", &metas5, 100);
    let seq5 = s5.namespaces.read().unwrap()["n"].seq;
    assert_eq!(s5.retire("n", 200), 4);
    let d5 = s5.delta("n", seq5).unwrap();
    assert_eq!(d5.removes.len(), 4);

    // delta_resync_max_keys = 0 disables the guard.
    let s6 = state_with_delta_limit(0);
    let keys6: Vec<String> = (0..20).map(|i| format!("k{i}")).collect();
    s6.claim("n", "i", 60, &keys6, 0);
    let metas6: Vec<ObjMeta> = keys6.iter().map(|k| meta(k, "-")).collect();
    s6.publish("n", "i", &metas6, 100);
    assert_eq!(s6.retire("n", 200), 20);
    let d6 = s6.delta("n", 0).unwrap();
    assert_eq!(d6.removes.len(), 20);
}

#[test]
fn publish_over_tombstone_and_parent_changes() {
    let mut cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    cfg.parsed_features.segment_v1_unsafe = true;
    cfg.parsed_features.delete_mode = "on".into();
    let s = KvcatState::new(cfg, None);
    s.claim("n", "i", 60, &["p".into(), "c".into(), "c2".into()], 0);
    s.publish(
        "n",
        "i",
        &[meta("p", "-"), meta("c", "p"), meta("c2", "p")],
        100,
    );
    // Change parent/xxh3 of existing Present c: SE-02 ownership rejects the
    // content change even with an active claim, leaving the row untouched.
    let mut m = meta("c", "c2");
    m.xxh3 = "bb".into();
    let (p, sk) = s.publish("n", "i", &[m.clone()], 200);
    assert_eq!((p, sk), (0, 1));
    {
        let map = s.namespaces.read().unwrap();
        let ns = map.get("n").unwrap();
        assert_eq!(ns.objs["c"].parent, "p");
        assert_eq!(ns.child_count["p"], 2);
        assert!(!ns.child_count.contains_key("c2"));
    }
    // Tombstone c then republish with new parent c2 (owner still holds claim
    // from the initial batch) updates child counts.
    s.report(
        "n",
        &ReportRequest {
            absent: vec![AbsentReport {
                key: "c".into(),
                reason: "404".into(),
            }],
            ..Default::default()
        },
        300,
    );
    assert_eq!(
        s.claim("n", "i", 60, &["c".into()], 300),
        vec!["granted".to_string()]
    );
    let (p, _) = s.publish("n", "i", &[m], 400);
    assert_eq!(p, 1);
    {
        let map = s.namespaces.read().unwrap();
        let ns = map.get("n").unwrap();
        assert_eq!(ns.child_count["p"], 1);
        assert_eq!(ns.child_count["c2"], 1);
    }
    // Tombstone c2 and republish over it (claim still active) restores child
    // count for p.
    s.report(
        "n",
        &ReportRequest {
            absent: vec![AbsentReport {
                key: "c2".into(),
                reason: "404".into(),
            }],
            ..Default::default()
        },
        500,
    );
    let map = s.namespaces.read().unwrap();
    let ns = map.get("n").unwrap();
    assert!(matches!(ns.objs["c2"].state, ObjState::Tomb { .. }));
    assert_eq!(ns.child_count["c2"], 1);
    drop(map);
    assert_eq!(
        s.claim("n", "i", 60, &["c2".into()], 500),
        vec!["granted".to_string()]
    );
    let (p, _) = s.publish("n", "i", &[meta("c2", "p")], 600);
    assert_eq!(p, 1);
    let map = s.namespaces.read().unwrap();
    assert_eq!(map.get("n").unwrap().child_count["p"], 1);
}

#[test]
fn report_access_absent_corrupt_frontier() {
    let s = state();
    s.claim("n", "i", 60, &["a".into(), "b".into(), "c".into()], 0);
    s.publish(
        "n",
        "i",
        &[meta("a", "-"), meta("b", "a"), meta("c", "b")],
        100,
    );
    let req = ReportRequest {
        instance: "i1".into(),
        applied_seq: 3,
        access: vec!["a".into()],
        absent: vec![AbsentReport {
            key: "b".into(),
            reason: "404".into(),
        }],
        corrupt: vec![AbsentReport {
            key: "c".into(),
            reason: "xxh3".into(),
        }],
        frontier: vec![
            FrontierReport {
                key: "f1".into(),
                req: "r1".into(),
            },
            FrontierReport {
                key: "f1".into(),
                req: "r1".into(),
            },
        ],
    };
    let resp = s.report("n", &req, 1000);
    assert_eq!(
        resp.frontier_counts,
        vec![
            FrontierCount {
                key: "f1".into(),
                count: 1
            },
            FrontierCount {
                key: "f1".into(),
                count: 1
            }
        ]
    );
    assert_eq!(s.frontier_count("n", "f1"), 1);
    assert_eq!(s.frontier_count("n", "missing"), 0);
    let resp2 = s.report(
        "n",
        &ReportRequest {
            frontier: vec![FrontierReport {
                key: "f1".into(),
                req: "r2".into(),
            }],
            ..Default::default()
        },
        2000,
    );
    assert_eq!(resp2.frontier_counts[0].count, 2);
    // Frontier expiry after 6h.
    let resp3 = s.report(
        "n",
        &ReportRequest {
            frontier: vec![FrontierReport {
                key: "f1".into(),
                req: "r3".into(),
            }],
            ..Default::default()
        },
        2000 + FRONTIER_TTL_MS + 1,
    );
    assert_eq!(resp3.frontier_counts[0].count, 1);
    // a still present, b and c tombstoned.
    {
        let map = s.namespaces.read().unwrap();
        let ns = map.get("n").unwrap();
        assert!(matches!(ns.objs["a"].state, ObjState::Present));
        assert_eq!(ns.objs["a"].hits, 1);
        assert_eq!(ns.objs["a"].t_access, 1000);
        assert!(matches!(ns.objs["b"].state, ObjState::Tomb { .. }));
        assert!(matches!(ns.objs["c"].state, ObjState::Tomb { .. }));
    }
    // Access during grace resets tombstone timer.
    s.report(
        "n",
        &ReportRequest {
            access: vec!["b".into()],
            ..Default::default()
        },
        5000,
    );
    let map = s.namespaces.read().unwrap();
    match map.get("n").unwrap().objs["b"].state {
        ObjState::Tomb { at_ms } => assert_eq!(at_ms, 5000),
        _ => panic!("expected tomb"),
    }
    drop(map);
    // Report for unknown key does nothing and instance applied_seq updates if exists.
    s.report(
        "n",
        &ReportRequest {
            access: vec!["zzz".into()],
            ..Default::default()
        },
        6000,
    );
    let hb = s.heartbeat("i1", &heartbeat("n", 0.0, 0.0, 1.0, 1.0), 6000);
    assert!(hb.epoch_ok);
    s.report(
        "n",
        &ReportRequest {
            instance: "i1".into(),
            applied_seq: 9,
            ..Default::default()
        },
        6000,
    );
    assert_eq!(s.instances.read().unwrap()["i1"].applied_seq, 9);
}

#[test]
fn register_rules() {
    let s = state();
    let f = json!({"model_fp": "a", "tokens_per_hash": 128});
    let d1 = Descriptor::new("n", "i1", "t1", f.clone()).unwrap();
    assert_eq!(s.register("n", "i1", &d1).status, "ok");
    // Same descriptor ok.
    assert_eq!(s.register("n", "i2", &d1).status, "ok");
    // Wrong ns mismatch.
    let wrong = Descriptor::new("other", "i", "t", f.clone()).unwrap();
    let r = s.register("n", "i2", &wrong);
    assert_eq!(r.status, "mismatch");
    assert_eq!(r.fields, vec!["ns_id".to_string()]);
    // Field mismatch returns sorted fields.
    let d2 = Descriptor::new("n", "i2", "t2", json!({"model_fp": "b"})).unwrap();
    let r = s.register("n", "i2", &d2);
    assert_eq!(r.status, "mismatch");
    assert_eq!(
        r.fields,
        vec!["model_fp".to_string(), "tokens_per_hash".to_string()]
    );
    // none_hash_fp can be filled later.
    let d3 = Descriptor::new(
        "n",
        "i2",
        "t2",
        json!({"model_fp": "a", "tokens_per_hash": 128, "none_hash_fp": "abcd"}),
    )
    .unwrap();
    assert_eq!(s.register("n", "i2", &d3).status, "ok");
    assert_eq!(
        s.namespaces.read().unwrap()["n"]
            .descriptor
            .as_ref()
            .unwrap()
            .fields["none_hash_fp"],
        json!("abcd")
    );
    // Different none hash now mismatches.
    let d4 = Descriptor::new(
        "n",
        "i3",
        "t3",
        json!({"model_fp": "a", "tokens_per_hash": 128, "none_hash_fp": "ffff"}),
    )
    .unwrap();
    assert_eq!(
        s.register("n", "i3", &d4).fields,
        vec!["none_hash_fp".to_string()]
    );
    // Non-string none_hash_fp differs from the existing string value.
    let d5 = Descriptor::new(
        "n",
        "i3",
        "t3",
        json!({"model_fp": "a", "tokens_per_hash": 128, "none_hash_fp": 5}),
    )
    .unwrap();
    assert_eq!(
        s.register("n", "i3", &d5).fields,
        vec!["none_hash_fp".to_string()]
    );
}

#[tokio::test]
async fn snapshot_and_filter() {
    let s = state();
    let empty = s.build_snapshot_cached("n", 10).await.unwrap();
    let de = decode_snapshot_bytes(&empty.binary).unwrap();
    assert_eq!(de.seq, 0);
    assert_eq!(de.keys, 0);
    assert!(de.filter.is_some());
    assert!(empty.snapshot.is_none());
    s.claim("n", "i", 60, &["k1".into(), "k2".into()], 0);
    s.publish("n", "i", &[meta("k1", "-"), meta("k2", "-")], 20);
    let cached = s.build_snapshot_cached("n", 30).await.unwrap();
    assert!(cached.snapshot.is_none());
    let decoded = decode_snapshot_bytes(&cached.binary).unwrap();
    assert_eq!(decoded.keys, 2);
    assert_eq!(decoded.seq, 1);
    let built_at = decoded.built_at_ms;
    let f = decoded.into_filter().unwrap().unwrap();
    assert!(f.contains_kid_bytes(b"k1"));
    assert!(f.contains_kid_bytes(b"k2"));
    // Binary bytes are shared (Bytes O(1) clone) on cache hits.
    let hit = s.snapshot_binary("n", 35).await.unwrap();
    assert_eq!(cached.binary.as_ptr(), hit.as_ptr());
    // Unchanged seq returns cached snapshot.
    let snap2 = s.build_snapshot_cached("n", 40).await.unwrap();
    let d2 = decode_snapshot_bytes(&snap2.binary).unwrap();
    assert_eq!(built_at, d2.built_at_ms);
    // JSON compatibility decodes from cached binary.
    let json = s.snapshot_json("n", 45).await.unwrap();
    let v: serde_json::Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(v["keys"], 2);
    assert_eq!(v["filter"]["kind"], "fuse16");
    // Tombstone invalidates (new seq) and reduces next snapshot count.
    s.report(
        "n",
        &ReportRequest {
            absent: vec![AbsentReport {
                key: "k1".into(),
                reason: "404".into(),
            }],
            ..Default::default()
        },
        50,
    );
    let snap3 = s.build_snapshot_cached("n", 60).await.unwrap();
    let d3 = decode_snapshot_bytes(&snap3.binary).unwrap();
    assert_eq!(d3.keys, 1);
    assert_eq!(d3.seq, 2);
    let f3 = d3.into_filter().unwrap().unwrap();
    assert!(f3.contains_kid_bytes(b"k2"));
    // Filter lazily restored from a persisted snapshot (ensure_filter).
    let mut map = s.namespaces.write().unwrap();
    let ns = map.get_mut("n").unwrap();
    assert!(ns.filter.is_some());
    ns.snapshot = Some(Snapshot {
        ns: "n".into(),
        seq: 2,
        keys: 1,
        filter: Some(match &f3 {
            kvs3_common::snapfmt::Filter::Fuse16(f) => f.to_snapshot(),
            kvs3_common::snapfmt::Filter::Bf16(_) => panic!("expected fuse16"),
        }),
        built_at_ms: 60,
    });
    ns.filter = None;
    ns.ensure_filter();
    assert!(ns.filter.is_some());
}

#[test]
fn heartbeat_shares_flags_epoch() {
    let s = state();
    let mut req = heartbeat("n", 10.0, 10.0, 1.0, 1.0);
    req.epoch = Some(0);
    let hb = s.heartbeat("i1", &req, 1000);
    assert_eq!(hb.read_grant_bytes_per_s, 10.0);
    assert_eq!(hb.write_grant_bytes_per_s, 10.0);
    assert!(hb.epoch_ok);
    assert_eq!(hb.share_ttl_s, 5);
    assert!(hb.read_enabled && hb.write_enabled);
    // Second instance competing for 11.5 GB/s read.
    let r2 = heartbeat("n", 20e9, 6e7, 1.0, 1.0);
    let hb2 = s.heartbeat("i2", &r2, 2000);
    // i1 demand 10, i2 demand 20e9: granting follows demand proportionally
    // rather than a constant link/N split.
    let hb1b = s.heartbeat("i1", &heartbeat("n", 10.0, 10.0, 1.0, 1.0), 2000);
    assert!(hb1b.read_grant_bytes_per_s > 0.0);
    assert!(hb2.read_grant_bytes_per_s <= 11.5e9 + 1.0);
    assert!(hb2.read_grant_bytes_per_s > hb1b.read_grant_bytes_per_s);
    // Two saturated, equal-demand instances split link fairly.
    let s_eq = state();
    let _a0 = s_eq.heartbeat("s1", &heartbeat("n", 50e9, 0.0, 1.0, 1.0), 2100);
    let b = s_eq.heartbeat("s2", &heartbeat("n", 50e9, 0.0, 1.0, 1.0), 2100);
    let a = s_eq.heartbeat("s1", &heartbeat("n", 50e9, 0.0, 1.0, 1.0), 2100);
    assert!((a.read_grant_bytes_per_s - 5.75e9).abs() < 1.0);
    assert!((b.read_grant_bytes_per_s - 5.75e9).abs() < 1.0);
    // Skewed saturated demands share proportionally to demand.
    let s_skew = state();
    let _c0 = s_skew.heartbeat("s1", &heartbeat("n", 30e9, 0.0, 1.0, 1.0), 2100);
    let d = s_skew.heartbeat("s2", &heartbeat("n", 10e9, 0.0, 1.0, 1.0), 2100);
    let c = s_skew.heartbeat("s1", &heartbeat("n", 30e9, 0.0, 1.0, 1.0), 2100);
    assert!((c.read_grant_bytes_per_s / d.read_grant_bytes_per_s - 3.0).abs() < 0.2);
    let j = *s.metrics.jain_fairness.lock().unwrap();
    assert!(j > 0.0 && j <= 1.0);
    assert_eq!(s.metrics.instances_active.load(Ordering::Relaxed), 2);
    // Flags admin.
    let nf = s.set_flags(
        "i1",
        &FlagsRequest {
            read_enabled: Some(false),
            write_enabled: None,
        },
    );
    assert_eq!(nf, Some((false, true)));
    assert!(s.set_flags("missing", &FlagsRequest::default()).is_none());
    let hb = s.heartbeat("i1", &heartbeat("n", 10.0, 10.0, 1.0, 1.0), 2500);
    assert!(!hb.read_enabled);
    assert!(hb.write_enabled);
    // Epoch bump fences old epoch.
    assert_eq!(s.bump_epoch_in_memory(), 1);
    let mut old = heartbeat("n", 10.0, 10.0, 1.0, 1.0);
    old.epoch = Some(0);
    let hb = s.heartbeat("i1", &old, 2600);
    assert_eq!(hb.epoch, 1);
    assert!(!hb.epoch_ok);
    old.epoch = Some(1);
    assert!(s.heartbeat("i1", &old, 2700).epoch_ok);
    // Inactive instance drops out after 5s and fallback share applies.
    let hb = s.heartbeat("i2", &heartbeat("n", 100e9, 1e9, 1.0, 1.0), 9000);
    assert!(hb.read_grant_bytes_per_s > 0.0);
    assert_eq!(s.metrics.instances_active.load(Ordering::Relaxed), 1);
    // Heartbeat with empty ns uses default.
    let hb = s.heartbeat("i3", &HeartbeatRequest::default(), 9100);
    assert_eq!(hb.epoch, 1);
    // ns disabled by GC blocks write_enabled.
    {
        let mut map = s.namespaces.write().unwrap();
        map.get_mut("n").unwrap().write_enabled = false;
    }
    let hb = s.heartbeat("i1", &heartbeat("n", 10.0, 10.0, 1.0, 1.0), 9200);
    assert!(!hb.write_enabled);
}

#[test]
fn retire_tombstones_present_only() {
    let s = state();
    assert_eq!(s.retire("missing", 0), 0);
    s.claim("n", "i", 60, &["a".into(), "b".into()], 0);
    s.publish("n", "i", &[meta("a", "-"), meta("b", "-")], 10);
    s.report(
        "n",
        &ReportRequest {
            absent: vec![AbsentReport {
                key: "a".into(),
                reason: "404".into(),
            }],
            ..Default::default()
        },
        20,
    );
    assert_eq!(s.retire("n", 30), 1);
    let map = s.namespaces.read().unwrap();
    let ns = map.get("n").unwrap();
    assert_eq!(ns.present_count(), 0);
    assert_eq!(ns.tombstone_count(), 2);
    // purge removes a tombstone and appends delta; purging missing returns false.
    drop(map);
    let mut map = s.namespaces.write().unwrap();
    let ns = map.get_mut("n").unwrap();
    assert!(ns.purge("a"));
    assert!(!ns.purge("a"));
    assert!(!ns.tombstone("missing", 100));
    assert!(!ns.tombstone("a", 100)); // already purged
}

#[test]
fn metrics_text_contains_all_names() {
    let s = state();
    let m = s.metrics;
    m.snapshot_build_seconds
        .observe(std::time::Duration::from_millis(100));
    m.reconcile_seconds
        .observe(std::time::Duration::from_millis(200));
    let text = m.prometheus();
    for name in [
        "objects",
        "usage_ratio",
        "tombstones",
        "delete_objects_total",
        "orphans",
        "grace_violation_total",
        "write_bytes_total",
        "dwpd_24h",
        "jain_fairness",
        "claim_conflicts_total",
        "instances_active",
        "snapshot_build_seconds",
        "reconcile_seconds",
        "persisted_load_errors_total",
        "wal_bytes_written_total",
        "state_bytes_written_total",
        "snapshot_bytes_written_total",
        "namespaces_reclaimed_total",
        "namespaces",
        "foreign_partitions_detected",
        "gc_due_backlog",
        "gc_delete_batches_total",
        "gc_delete_batch_errors_total",
        "gc_delete_key_errors_total",
        "gc_delete_errors_total",
        "gc_purged_total",
        "gc_poisoned_total",
        "gc_delete_seconds",
    ] {
        assert!(
            text.contains(&format!("kvs3_kvcat_{name}")),
            "missing {name}"
        );
    }
}

#[test]
fn classes() {
    assert_eq!(Class::parse("session"), Class::Session);
    assert_eq!(Class::parse("shared"), Class::Shared);
    assert_eq!(Class::parse("weird"), Class::Auto);
    assert_eq!(Class::parse("auto").as_str(), "auto");
    assert!(Class::Auto.order() < Class::Session.order());
    assert!(Class::Session.order() < Class::Shared.order());
    let e = state();
    assert!(!e.cfg.s3_bucket.is_empty());
}

#[tokio::test]
async fn epoch_persists_across_restart() {
    use kvs3_common::s3::memory::MemoryStore;
    let store = Arc::new(MemoryStore::new());
    let cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        auth_token: Some("t".into()),
        ..Default::default()
    };
    let s1 = KvcatState::new(cfg.clone(), Some(store.clone()));
    assert_eq!(s1.load_epoch().await.unwrap(), 0);
    assert_eq!(s1.bump_epoch_persisted().await.unwrap(), 1);
    let s2 = KvcatState::new(cfg, Some(store));
    assert_eq!(s2.load_epoch().await.unwrap(), 1);
    assert_eq!(s2.bump_epoch_persisted().await.unwrap(), 2);
}
#[tokio::test]
async fn epoch_monotonic_and_legacy_migration() {
    use kvs3_common::s3::memory::MemoryStore;
    let store = Arc::new(MemoryStore::new());
    let cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    // New partitioned key already contains epoch 5.
    let doc = serde_json::to_vec(&json!({"epoch":5,"generation":"gen1","bucket":"kv"})).unwrap();
    store.put_sync("meta", "_epoch/kv.json", doc, Default::default());
    let s = KvcatState::new(cfg.clone(), Some(store.clone()));
    assert_eq!(s.load_epoch().await.unwrap(), 5);
    assert_eq!(s.epoch_info().1, "gen1");
    // Roll the file back to epoch 2: load must not lower in-memory epoch and
    // must repair the file monotonically.
    let old = serde_json::to_vec(&json!({"epoch":2,"generation":"gen1","bucket":"kv"})).unwrap();
    store.put_sync("meta", "_epoch/kv.json", old, Default::default());
    assert_eq!(s.load_epoch().await.unwrap(), 5);
    assert_eq!(s.epoch_info().0, 5);
    let repaired = store.get_sync("meta", "_epoch/kv.json").unwrap().body;
    let v: serde_json::Value = serde_json::from_slice(&repaired).unwrap();
    assert_eq!(v["epoch"], json!(5));
    // Bump reads the file first and never writes an epoch smaller than either
    // the file or the in-memory value.
    let s2 = KvcatState::new(cfg.clone(), Some(store.clone()));
    store.put_sync(
        "meta",
        "_epoch/kv.json",
        serde_json::to_vec(&json!({"epoch":9,"generation":"gen1","bucket":"kv"})).unwrap(),
        Default::default(),
    );
    assert_eq!(s2.bump_epoch_persisted().await.unwrap(), 10);
    let last = store.get_sync("meta", "_epoch/kv.json").unwrap().body;
    let lv: serde_json::Value = serde_json::from_slice(&last).unwrap();
    assert_eq!(lv["epoch"], json!(10));
    // Old root _epoch.json is read once and migrated to the partition key
    // only when legacy_epoch_import is enabled.
    let mut legacy_cfg = cfg.clone();
    legacy_cfg.parsed_features.legacy_epoch_import = true;
    let store2 = Arc::new(MemoryStore::new());
    store2.put_sync(
        "meta",
        "_epoch.json",
        serde_json::to_vec(&json!({"epoch":7})).unwrap(),
        Default::default(),
    );
    let s3 = KvcatState::new(legacy_cfg.clone(), Some(store2.clone()));
    assert_eq!(s3.load_epoch().await.unwrap(), 7);
    let migrated = store2.get_sync("meta", "_epoch/kv.json").unwrap().body;
    let mv: serde_json::Value = serde_json::from_slice(&migrated).unwrap();
    assert_eq!(mv["epoch"], json!(7));
    assert_eq!(mv["bucket"], json!("kv"));
    // Bucket mismatch in epoch doc is rejected.
    store2.put_sync(
        "meta",
        "_epoch/kv.json",
        serde_json::to_vec(&json!({"epoch":8,"bucket":"other"})).unwrap(),
        Default::default(),
    );
    let s4 = KvcatState::new(legacy_cfg, Some(store2));
    assert!(s4
        .load_epoch()
        .await
        .unwrap_err()
        .contains("belongs to bucket"));
}

#[test]
fn register_top_level_bucket_and_authority() {
    let s = state();
    let mut d = Descriptor::new("n", "i1", "t1", json!({"model_fp":"a"})).unwrap();
    d.bucket = "other".into();
    let r = s.register("n", "i1", &d);
    assert_eq!(r.status, "mismatch");
    assert_eq!(r.fields, vec!["bucket".to_string()]);
    assert!(s.namespaces.read().unwrap().get("n").is_none());
    let auth = r.authority.clone().unwrap();
    assert_eq!(auth.bucket, "kv");
    assert_eq!(auth.meta_bucket, "meta");
    assert_eq!(auth.state_format, "v1");
    assert!(!r.caps.is_empty());
    let mut ok = Descriptor::new("n", "i1", "t1", json!({"model_fp":"a"})).unwrap();
    ok.bucket = "kv".into();
    let r = s.register("n", "i1", &ok);
    assert_eq!(r.status, "ok");
    assert!(r.authority.is_some());
    assert_eq!(r.timeline, 0);
    assert_eq!(r.fork_seq, 0);
    assert!(s.namespaces.read().unwrap().contains_key("n"));
}

#[tokio::test]
async fn frontier_only_report_does_not_take_directory_lock() {
    let s = Arc::new(state());
    s.ensure_ns("n");
    let s2 = s.clone();
    let handle = std::thread::spawn(move || {
        let _g = s2.namespaces.write().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(250));
    });
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    let t0 = std::time::Instant::now();
    let resp = s.report(
        "n",
        &ReportRequest {
            frontier: vec![FrontierReport {
                key: "fk".into(),
                req: "r1".into(),
            }],
            ..Default::default()
        },
        1000,
    );
    assert!(t0.elapsed() < std::time::Duration::from_millis(150));
    assert_eq!(resp.frontier_counts[0].count, 1);
    handle.join().unwrap();
}

#[tokio::test]
async fn readyz_loop_and_persist_stall_reasons() {
    let s = state();
    s.ensure_ns("n");
    s.loops
        .gc
        .last_done_ms
        .store(0, std::sync::atomic::Ordering::Relaxed);
    let body = s.boot.ready_status(&s);
    assert!(!body.ready);
    assert!(body.reasons.iter().any(|r| r == "loop_stalled:gc"));
    s.loops
        .gc
        .last_done_ms
        .store(real_now_ms(), std::sync::atomic::Ordering::Relaxed);
    let now = real_now_ms();
    {
        let mut t = s.persist_track.lock().unwrap();
        t.insert(
            "n".into(),
            PersistTrack {
                oldest_dirty_ms: now.saturating_sub(100_000).max(1),
                full_elapsed_ms: 0,
            },
        );
    }
    let body = s.boot.ready_status(&s);
    assert!(!body.ready);
    assert!(body.reasons.iter().any(|r| r == "persist_stalled:n"));
}

#[test]
fn register_bucket_mismatch_rejected() {
    let s = state();
    let d = Descriptor::new(
        "n",
        "i1",
        "t1",
        json!({"model_fp":"a","tokens_per_hash":128,"bucket":"other"}),
    )
    .unwrap();
    let r = s.register("n", "i1", &d);
    assert_eq!(r.status, "mismatch");
    assert_eq!(r.fields, vec!["bucket".to_string()]);
    let ok = Descriptor::new(
        "n",
        "i1",
        "t1",
        json!({"model_fp":"a","tokens_per_hash":128,"bucket":"kv"}),
    )
    .unwrap();
    assert_eq!(s.register("n", "i1", &ok).status, "ok");
}

#[tokio::test]
async fn purge_does_not_append_delta_and_republish_over_tombstone() {
    let mut cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    cfg.parsed_features.segment_v1_unsafe = true;
    cfg.parsed_features.delete_mode = "on".into();
    let s = KvcatState::new(cfg, None);
    s.claim("n", "i", 60, &["k".into()], 0);
    s.publish("n", "i", &[meta("k", "-")], 10);
    let seq0 = s.namespaces.read().unwrap()["n"].seq;
    s.report(
        "n",
        &ReportRequest {
            absent: vec![AbsentReport {
                key: "k".into(),
                reason: "404".into(),
            }],
            ..Default::default()
        },
        20,
    );
    let seq1 = s.namespaces.read().unwrap()["n"].seq;
    assert_eq!(seq1, seq0 + 1);
    {
        let mut map = s.namespaces.write().unwrap();
        let st = map.get_mut("n").unwrap();
        assert!(st.purge("k"));
        assert_eq!(st.seq, seq1);
        assert_eq!(st.present_count(), 0);
        assert_eq!(st.tombstone_count(), 0);
    }
    // Republishing over a tombstone restores counters and removes due entry.
    s.claim("n", "i", 60, &["j".into()], 0);
    s.publish("n", "i", &[meta("j", "-")], 30);
    s.report(
        "n",
        &ReportRequest {
            absent: vec![AbsentReport {
                key: "j".into(),
                reason: "404".into(),
            }],
            ..Default::default()
        },
        40,
    );
    let mut m = meta("j", "-");
    m.xxh3 = "bb".into();
    // Missing/absent tombstones require an active claim before republish
    // (SE-02); the original claim was consumed by the first publish.
    assert_eq!(s.publish("n", "i", std::slice::from_ref(&m), 50).0, 0);
    assert_eq!(
        s.claim("n", "i", 60, &["j".into()], 60),
        vec!["granted".to_string()]
    );
    let (p, _) = s.publish("n", "i", &[m], 60);
    assert_eq!(p, 1);
    let map = s.namespaces.read().unwrap();
    let st = map.get("n").unwrap();
    assert_eq!(st.present_count(), 1);
    assert_eq!(st.tombstone_count(), 0);
    assert!(st.due_index.is_empty());
    assert!(st.leaf_index.contains(&(0, 60, "j".to_string())));
}
#[tokio::test]
async fn report_notifies_only_on_seq_change() {
    use tokio::time::{timeout, Duration};
    let s = state();
    s.claim("n", "i", 60, &["k".into()], 0);
    s.publish("n", "i", &[meta("k", "-")], 10);
    let notified = s.snapshot_notify.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    // Access-only report updates t_access but does not change seq.
    s.report(
        "n",
        &ReportRequest {
            access: vec!["k".into()],
            ..Default::default()
        },
        20,
    );
    assert!(
        timeout(Duration::from_millis(30), &mut notified)
            .await
            .is_err(),
        "no notify without seq change"
    );
    // Tombstone appends a delta and wakes snapshot builders.
    s.report(
        "n",
        &ReportRequest {
            absent: vec![AbsentReport {
                key: "k".into(),
                reason: "404".into(),
            }],
            ..Default::default()
        },
        30,
    );
    assert!(
        timeout(Duration::from_millis(30), &mut notified)
            .await
            .is_ok(),
        "notify on seq change"
    );
}

#[tokio::test]
async fn snapshot_build_single_flight() {
    let s = state();
    s.ensure_ns("n");
    {
        let mut map = s.namespaces.write().unwrap();
        let st = map.get_mut("n").unwrap();
        for i in 0..200 {
            st.insert_present(&format!("k{i:04}"), &meta(&format!("k{i:04}"), "-"), 1, 1);
        }
    }
    let (a, b) = tokio::join!(
        s.build_snapshot_cached("n", 10),
        s.build_snapshot_cached("n", 11)
    );
    let a = a.unwrap();
    let b = b.unwrap();
    assert_eq!(a.binary.as_ptr(), b.binary.as_ptr());
    assert_eq!(a.seq, b.seq);
}

#[test]
fn delta_partition_point_boundaries() {
    let s = state();
    s.ensure_ns("n");
    {
        let mut map = s.namespaces.write().unwrap();
        let st = map.get_mut("n").unwrap();
        for i in 0..8000usize {
            st.append_delta(
                vec![ObjMeta {
                    key: format!("k{i:05}"),
                    len: 1,
                    pos: 0,
                    parent: "-".into(),
                    class: "auto".into(),
                    xxh3: "aa".into(),
                    durability: String::new(),
                    seg: String::new(),
                    seg_off: 0,
                    mac: String::new(),
                }],
                vec![],
            );
        }
    }
    let mid = s.delta("n", 4000).unwrap();
    assert_eq!(mid.seq, 8000);
    assert_eq!(mid.adds.len(), 4000);
    assert_eq!(mid.adds[0].key, "k04000");
    assert_eq!(mid.adds[3999].key, "k07999");
    assert!(s.delta("n", 8000).unwrap().adds.is_empty());
    let last = s.delta("n", 7999).unwrap();
    assert_eq!(last.adds.len(), 1);
    assert_eq!(last.adds[0].key, "k07999");
}

#[test]
fn durability_temp_index_publish_update_tombstone_and_legacy_serde() {
    let s = state();
    s.ensure_ns("n");
    let mut tm = meta("t", "-");
    tm.durability = "temp".into();
    s.claim("n", "i", 60, &["t".into()], 0);
    let (p, sk) = s.publish("n", "i", &[tm.clone()], 100);
    assert_eq!((p, sk), (1, 0));
    {
        let map = s.namespaces.read().unwrap();
        let ns = map.get("n").unwrap();
        assert_eq!(ns.objs["t"].durability, Durability::Temp);
        assert!(ns.temp_index.contains(&(100, "t".to_string())));
        let last = ns.log.back().unwrap();
        assert_eq!(last.adds[0].durability, "temp");
        assert!(matches!(ns.objs["t"].state, ObjState::Present));
    }
    // Re-publish same content with changed durability: no delta, no seq
    // bump, index updated.
    let seq_before = s.namespaces.read().unwrap()["n"].seq;
    let (p2, sk2) = s.publish("n", "i", &[meta("t", "-")], 200);
    assert_eq!((p2, sk2), (0, 1));
    {
        let map = s.namespaces.read().unwrap();
        let ns = map.get("n").unwrap();
        assert_eq!(ns.seq, seq_before);
        assert_eq!(ns.objs["t"].durability, Durability::Durable);
        assert!(ns.temp_index.is_empty());
    }
    // Durable->temp same-content publish is ignored (SE-02); row stays
    // durable and is not TTL-indexed.
    let (p3, _) = s.publish("n", "i", &[tm.clone()], 300);
    assert_eq!(p3, 0);
    {
        let map = s.namespaces.read().unwrap();
        let ns = map.get("n").unwrap();
        assert_eq!(ns.objs["t"].durability, Durability::Durable);
        assert!(ns.temp_index.is_empty());
    }
    {
        let mut map = s.namespaces.write().unwrap();
        let ns = map.get_mut("n").unwrap();
        assert!(ns.tombstone("t", 400));
        assert!(ns.temp_index.is_empty());
        assert!(ns.due_index.contains(&(400, "t".to_string())));
        assert!(ns.durable_due_index.contains(&(400, "t".to_string())));
        assert!(!ns.temp_due_index.contains(&(400, "t".to_string())));
        // Rebuild from objs restores all derived indexes for a tombstone.
        ns.rebuild_indexes();
        assert!(ns.due_index.contains(&(400, "t".to_string())));
        assert!(ns.durable_due_index.contains(&(400, "t".to_string())));
        assert!(!ns.temp_due_index.contains(&(400, "t".to_string())));
        assert!(ns.purge("t"));
        assert!(ns.due_index.is_empty());
        assert!(ns.temp_due_index.is_empty());
        assert!(ns.temp_index.is_empty());
    }
    // Republish temp then rebuild_indexes restores present temp_index.
    let mut tm2 = meta("u", "-");
    tm2.durability = "temp".into();
    {
        let mut map = s.namespaces.write().unwrap();
        let ns = map.get_mut("n").unwrap();
        ns.insert_present("u", &tm2, 500, 555);
        ns.rebuild_indexes();
        assert!(ns.temp_index.contains(&(555, "u".to_string())));
    }
    // Legacy Obj JSON without durability defaults to Durable.
    let legacy: Obj = serde_json::from_str(
            r#"{"len":1,"pos":0,"parent":"-","class":"auto","xxh3":"aa","t_store":1,"t_access":1,"hits":0,"state":{"state":"present"}}"#,
        )
        .unwrap();
    assert_eq!(legacy.durability, Durability::Durable);
    assert_eq!(Durability::parse(""), Durability::Durable);
    assert_eq!(Durability::parse("durable"), Durability::Durable);
    assert_eq!(Durability::parse("temp"), Durability::Temp);
    assert_eq!(Durability::Temp.as_str(), "temp");
    assert_eq!(Durability::Durable.meta_string(), "");
    assert_eq!(Durability::Temp.meta_string(), "temp");
    assert_eq!(Durability::Temp.bucket(&s.cfg), "kv");
}

#[test]
fn durability_bucket_selection_temp_bucket() {
    let cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        temp_bucket: Some("kv-temp".into()),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    assert_eq!(Durability::Temp.bucket(&cfg), "kv-temp");
    assert_eq!(Durability::Durable.bucket(&cfg), "kv");
    let cfg_blank = Config {
        temp_bucket: Some(String::new()),
        ..cfg
    };
    assert_eq!(Durability::Temp.bucket(&cfg_blank), "kv");
}

#[test]
fn segment_refcounts_segmap_and_legacy_obj_serde() {
    let s = state();
    s.ensure_ns("n");
    let mut a = meta("a", "-");
    a.seg = "seg/n/aa/bb/1-i0000000000000000-job-0.seg".into();
    a.seg_off = 0;
    a.mac = "ma".into();
    let mut b = meta("b", "-");
    b.seg = a.seg.clone();
    b.seg_off = 128;
    b.mac = "mb".into();
    b.durability = "temp".into();
    let (p, sk) = s.publish("n", "i", &[a.clone(), b.clone()], 100);
    assert_eq!((p, sk), (2, 0));
    {
        let map = s.namespaces.read().unwrap();
        let ns = map.get("n").unwrap();
        assert_eq!(ns.seg_ref_count(&a.seg), 2);
        let o = &ns.objs["a"];
        assert_eq!(o.seg, a.seg);
        assert_eq!(o.seg_off, 0);
        assert_eq!(o.mac, "ma");
    }
    let entries = s.segmap("n", &["b".into(), "zz".into(), "a".into()]);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].key, "b");
    assert_eq!(entries[0].durability, "temp");
    assert_eq!(entries[0].seg_off, 128);
    assert_eq!(entries[1].key, "a");
    assert!(entries[1].durability.is_empty());
    // Same content republish updates mac/seg without delta, refs updated.
    let mut a2 = a.clone();
    a2.seg = "seg/n/aa/bb/2-i0000000000000000-job-1.seg".into();
    a2.mac = "ma2".into();
    let (p, sk) = s.publish("n", "i", &[a2.clone()], 200);
    assert_eq!((p, sk), (0, 1));
    {
        let map = s.namespaces.read().unwrap();
        let ns = map.get("n").unwrap();
        assert_eq!(ns.seg_ref_count(&a.seg), 1);
        assert_eq!(ns.seg_ref_count(&a2.seg), 1);
        assert_eq!(ns.objs["a"].mac, "ma2");
        assert_eq!(ns.objs["a"].seg, a2.seg);
    }
    // Tombstone decrements; purging a tombstone must not double-decrement.
    {
        let mut map = s.namespaces.write().unwrap();
        let ns = map.get_mut("n").unwrap();
        assert!(ns.apply_tombstone("a", 300).is_some());
        assert_eq!(ns.seg_ref_count(&a2.seg), 0);
        assert!(ns.purge("a"));
        assert_eq!(ns.seg_ref_count(&a.seg), 1);
        assert!(ns.apply_tombstone("b", 310).is_some());
        assert_eq!(ns.seg_ref_count(&a.seg), 0);
        assert!(ns.purge("b"));
    }
    // rebuild_indexes restores refcounts from Present objs and clears stale.
    let mut c = meta("c", "-");
    c.seg = a.seg.clone();
    c.mac = "mc".into();
    let mut d = meta("d", "-");
    d.seg = a.seg.clone();
    d.seg_off = 256;
    d.mac = "md".into();
    s.publish("n", "i", &[c.clone(), d.clone()], 400);
    {
        let mut map = s.namespaces.write().unwrap();
        let ns = map.get_mut("n").unwrap();
        ns.rebuild_indexes();
        assert_eq!(ns.seg_ref_count(&a.seg), 2);
        assert_eq!(ns.seg_ref_count(&a2.seg), 0);
    }
    // Delta emits new segment fields.
    let mut e = meta("e", "-");
    e.seg = "seg/n/aa/bb/3-i0000000000000000-job-2.seg".into();
    e.seg_off = 512;
    e.mac = "me".into();
    s.publish("n", "i", &[e.clone()], 500);
    let delta = s.delta("n", 0).unwrap();
    let add = delta.adds.iter().find(|m| m.key == "e").unwrap();
    assert_eq!(add.seg, e.seg);
    assert_eq!(add.seg_off, 512);
    assert_eq!(add.mac, "me");
    // Persisted Obj JSON with segment fields round-trips; legacy defaults.
    let legacy: Obj = serde_json::from_str(
            r#"{"len":1,"pos":0,"parent":"-","class":"auto","xxh3":"aa","t_store":1,"t_access":1,"hits":0,"state":{"state":"present"},"durability":"durable","seg":"seg/n/aa/bb/1-i-job-0.seg","seg_off":64,"mac":"mm"}"#,
        )
        .unwrap();
    assert_eq!(legacy.seg, "seg/n/aa/bb/1-i-job-0.seg");
    assert_eq!(legacy.seg_off, 64);
    assert_eq!(legacy.mac, "mm");
    let old: Obj = serde_json::from_str(
            r#"{"len":1,"pos":0,"parent":"-","class":"auto","xxh3":"aa","t_store":1,"t_access":1,"hits":0,"state":{"state":"present"}}"#,
        )
        .unwrap();
    assert!(old.seg.is_empty());
    assert_eq!(old.seg_off, 0);
    assert!(old.mac.is_empty());
}

#[test]
fn claim_reaper_revokes_lost_writer_and_boot_change() {
    let s = state();
    let _ = s.heartbeat("owner", &heartbeat("n", 0.0, 0.0, 1.0, 1.0), 1000);
    let r = s.claim_full("n", "owner", "bootA", 60, 5000, &["k1".into()], 1000);
    assert_eq!(r, vec!["granted"]);
    // Still alive at 4 s -> no revoke.
    assert_eq!(s.claim_reaper_tick(4000), 0);
    // Heartbeat stopped: by 5001 the batch is 4 s old and owner not alive.
    assert_eq!(s.claim_reaper_tick(5001), 1);
    let r = s.claim_full("n", "other", "b", 60, 0, &["k1".into()], 5002);
    assert_eq!(r, vec!["granted"]);
    // New boot id revokes the old boot's claims.
    let s2 = state();
    let _ = s2.heartbeat_ext(
        "i",
        &heartbeat("n", 0.0, 0.0, 1.0, 1.0),
        &crate::state::HeartbeatExt {
            boot_id: "old".into(),
            ..Default::default()
        },
        10,
    );
    assert_eq!(
        s2.claim_full("n", "i", "old", 60, 0, &["k".into()], 10),
        vec!["granted"]
    );
    let _ = s2.heartbeat_ext(
        "i",
        &heartbeat("n", 0.0, 0.0, 1.0, 1.0),
        &crate::state::HeartbeatExt {
            boot_id: "new".into(),
            ..Default::default()
        },
        6000,
    );
    assert_eq!(
        s2.claim_full("n", "j", "b", 60, 0, &["k".into()], 6001),
        vec!["granted"]
    );
}

#[test]
fn delta_wire_segments_and_long_poll_timeline() {
    let s = state();
    s.ensure_ns("n");
    let r = s.claim_full(
        "n",
        "iid",
        "boot",
        60,
        10_000,
        &["aa-g0".into(), "bb-g0".into()],
        1000,
    );
    assert_eq!(r, vec!["granted", "granted"]);
    let d = s.delta_wire("n", 0, Some("reader"), 1000).unwrap();
    assert_eq!(d.tentative.len(), 1);
    assert_eq!(d.tentative[0].rows, 2);
    assert_eq!(d.tentative[0].owner16.len(), 16);
    // HEAD shape (no instance param) still returns per-key entries.
    let dh = s.delta_wire("n", 0, None, 1000).unwrap();
    assert_eq!(dh.tentative.len(), 2);
    // Boot change heartbeat timestamp in ms space: claim TTL clamp.
    let r = s.claim_full("n", "z", "", 9999, 0, &["cc-g0".into()], 1000);
    assert_eq!(r, vec!["granted"]);
    let exp = s.namespaces.read().unwrap()["n"]
        .claim_table
        .batches
        .values()
        .last()
        .unwrap()
        .exp_ms;
    assert!(exp <= 1000 + 600_000);
}

#[test]
fn takeover_quarantine_blocks_tomb_claim_until_expiry() {
    let s = state();
    s.claim("n", "i", 60, &["k".into()], 0);
    s.publish("n", "i", &[meta("k", "-")], 10);
    s.report(
        "n",
        &ReportRequest {
            absent: vec![AbsentReport {
                key: "k".into(),
                reason: "404".into(),
            }],
            ..Default::default()
        },
        20,
    );
    s.start_takeover_quarantine(1000);
    assert!(!s.deletes_allowed(1000));
    assert!(s.deletes_allowed(1000 + crate::fence::TAKEOVER_QUARANTINE_MS));
    assert_eq!(
        s.claim_full("n", "j", "b", 60, 0, &["k".into()], 1500),
        vec!["busy"]
    );
    // After quarantine expiry, tombstoned verdict returns.
    assert_eq!(
        s.claim_full(
            "n",
            "j",
            "b",
            60,
            0,
            &["k".into()],
            1000 + crate::fence::TAKEOVER_QUARANTINE_MS
        ),
        vec!["tombstoned"]
    );
}

#[test]
fn timeline_history_and_safe_seq() {
    let s = state();
    s.timeline.store(5, Ordering::Relaxed);
    s.record_timeline(5, 10);
    s.record_timeline(7, 30);
    assert_eq!(s.safe_seq_for(5), 30);
    assert!(s.timeline_acceptable(5));
    assert!(!s.timeline_acceptable(1));
    assert!(s.timeline_acceptable(7));
}

fn derived_consistent(st: &NsState) -> bool {
    let mut scan = NsState {
        objs: st.objs.clone(),
        ..NsState::default()
    };
    scan.rebuild_indexes();
    scan.present_count == st.present_count
        && scan.tomb_count == st.tomb_count
        && scan.present_bytes == st.present_bytes
        && scan.tomb_bytes == st.tomb_bytes
        && scan.present_keys == st.present_keys
        && scan.child_count == st.child_count
        && scan.seg_refs == st.seg_refs
        && scan.leaf_index == st.leaf_index
        && scan.due_index == st.due_index
        && scan.temp_index == st.temp_index
        && scan.durable_due_index == st.durable_due_index
        && scan.temp_due_index == st.temp_due_index
}

#[test]
fn replay_republish_updates_parent_and_class_indexes() {
    let mut st = NsState::default();
    let mut first = meta("k", "-");
    first.len = 0;
    st.replay_add_present(&first, 100);
    // Same key/len/xxh3 but a different class/parent must be a full replace.
    let mut second = first.clone();
    second.class = "shared".into();
    second.parent = "p".into();
    st.replay_add_present(&second, 100);
    assert!(derived_consistent(&st), "changed parent/class drifted");
    // Self-parent -> no-parent transition must not leave a stale leaf entry
    // when the replacement also changes class.
    let mut self_parent = meta("s", "s");
    self_parent.len = 0;
    st.replay_add_present(&self_parent, 100);
    let mut detached = self_parent.clone();
    detached.parent = "-".into();
    detached.class = "shared".into();
    st.replay_add_present(&detached, 100);
    assert!(derived_consistent(&st), "self-parent replacement drifted");
}

#[test]
fn duplicate_boot_id_disables_heartbeat_rw() {
    let s = state();
    let hb = heartbeat("n", 0.0, 0.0, 1.0, 1.0);
    let _ = s.heartbeat_ext(
        "i1",
        &hb,
        &crate::state::HeartbeatExt {
            boot_id: "sameboot".into(),
            ..Default::default()
        },
        100,
    );
    let r2 = s.heartbeat_ext(
        "i2",
        &hb,
        &crate::state::HeartbeatExt {
            boot_id: "sameboot".into(),
            ..Default::default()
        },
        110,
    );
    assert!(!r2.base.read_enabled && !r2.base.write_enabled);
    let r3 = s.heartbeat_ext(
        "i2",
        &hb,
        &crate::state::HeartbeatExt {
            boot_id: "otherboot".into(),
            ..Default::default()
        },
        120_000,
    );
    // Same instance id new boot within 5s is a duplicate (409); advance time.
    assert!(r3.base.read_enabled && r3.base.write_enabled);
}

#[test]
fn multi_bucket_registration_binds_namespace() {
    let mut cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kvA".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    cfg.parsed_features.buckets = vec![
        crate::config::BucketCfg {
            name: "kvA".into(),
            ..Default::default()
        },
        crate::config::BucketCfg {
            name: "kvB".into(),
            ..Default::default()
        },
    ];
    let s = KvcatState::new(cfg, None);
    let mut d = Descriptor::new("n", "i", "t", json!({"model_fp": "a"})).unwrap();
    d.bucket = "kvB".into();
    assert_eq!(s.register("n", "i", &d).status, "ok");
    assert_eq!(s.bucket_for_ns("n"), "kvB");
    // Same ns registered under another bucket is 409/mismatch.
    let mut d2 = d.clone();
    d2.bucket = "kvA".into();
    let r = s.register("n", "i", &d2);
    assert_eq!(r.status, "mismatch");
    assert!(r.fields.contains(&"bucket".to_string()));
    // Unknown bucket rejected for a new ns and leaves no namespace.
    let mut d3 = Descriptor::new("n2", "i", "t", json!({"model_fp": "a"})).unwrap();
    d3.bucket = "kvZ".into();
    assert_eq!(s.register("n2", "i", &d3).status, "mismatch");
    assert!(!s.knows_ns("n2"));
}

#[test]
fn se02_publish_ownership_durability_and_tomb_reasons() {
    let mut cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    cfg.parsed_features.segment_v1_unsafe = true;
    cfg.parsed_features.delete_mode = "on".into();
    let s = KvcatState::new(cfg, None);
    // Durable publish.
    let mut m = meta("k1", "-");
    m.xxh3 = "aa".into();
    assert_eq!(s.publish("n", "i", std::slice::from_ref(&m), 100), (1, 0));
    // Present different content without claim -> conflict, row unchanged.
    let mut diff = m.clone();
    diff.xxh3 = "bb".into();
    assert_eq!(
        s.publish("n", "i", std::slice::from_ref(&diff), 200),
        (0, 1)
    );
    {
        let map = s.namespaces.read().unwrap();
        assert_eq!(map["n"].objs["k1"].xxh3, "aa");
    }
    assert_eq!(
        s.metrics
            .publish_rejected_counts
            .lock()
            .unwrap()
            .get("conflict")
            .copied(),
        Some(1)
    );
    // Same-content durable->temp is ignored (SE-02). temp->durable updates.
    let mut temp_same = m.clone();
    temp_same.durability = "temp".into();
    assert_eq!(
        s.publish("n", "i", std::slice::from_ref(&temp_same), 300),
        (0, 1)
    );
    {
        let map = s.namespaces.read().unwrap();
        let st = &map["n"];
        assert_eq!(st.objs["k1"].durability, Durability::Durable);
        assert!(!st.temp_index.contains(&(100, "k1".to_string())));
    }
    let mut temp = meta("k2", "-");
    temp.durability = "temp".into();
    assert_eq!(
        s.publish("n", "i", std::slice::from_ref(&temp), 400),
        (1, 0)
    );
    let mut durable = temp.clone();
    durable.durability = "durable".into();
    assert_eq!(
        s.publish("n", "i", std::slice::from_ref(&durable), 500),
        (0, 1)
    );
    {
        let map = s.namespaces.read().unwrap();
        assert_eq!(map["n"].objs["k2"].durability, Durability::Durable);
        assert!(!map["n"].temp_index.contains(&(400, "k2".to_string())));
    }
    // Tomb from an absent/corrupt report requires a claim; other tomb reasons
    // and a held claim are accepted.
    {
        let mut map = s.namespaces.write().unwrap();
        let st = map.get_mut("n").unwrap();
        st.tombstone_reason("k1", 600, "absent");
    }
    assert_eq!(s.publish("n", "i", std::slice::from_ref(&m), 700), (0, 1));
    assert_eq!(
        s.metrics
            .publish_rejected_counts
            .lock()
            .unwrap()
            .get("needs_claim")
            .copied(),
        Some(1)
    );
    assert_eq!(
        s.claim("n", "i", 60, &["k1".into()], 800),
        vec!["granted".to_string()]
    );
    assert_eq!(s.publish("n", "i", std::slice::from_ref(&m), 800).0, 1);
    // Deleting tombstone is rejected unless in takeover quarantine.
    {
        let mut map = s.namespaces.write().unwrap();
        let st = map.get_mut("n").unwrap();
        st.tombstone_reason("k1", 900, "lru");
        st.objs.get_mut("k1").unwrap().deleting = true;
    }
    assert_eq!(s.publish("n", "i", std::slice::from_ref(&m), 900), (0, 1));
    assert_eq!(
        s.metrics
            .publish_rejected_counts
            .lock()
            .unwrap()
            .get("deleting")
            .copied(),
        Some(1)
    );
}

#[test]
fn publish_batches_delta_and_auto_key_change_window() {
    let mut cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    cfg.delta_log_capacity = 4;
    cfg.parsed_features.snapshot_mode = "auto".into();
    cfg.parsed_features.delta_log_max_changes = 10;
    let s = KvcatState::new(cfg, None);
    let metas: Vec<ObjMeta> = (0..4).map(|i| meta(&format!("b{i}"), "-")).collect();
    let (p, _, seq) = s.publish_with_seq("n", "i", &metas, 100);
    assert_eq!(p, 4);
    assert_eq!(seq, 1, "one publish batch must consume one seq");
    {
        let map = s.namespaces.read().unwrap();
        assert_eq!(map["n"].log.len(), 1);
    }
    // Auto snapshot mode trims by delta_log_max_changes key changes, not the
    // legacy delta_log_capacity entry count.
    for i in 0..20 {
        let m = meta(&format!("k{i}"), "-");
        let _ = s.publish("n", "i", std::slice::from_ref(&m), 200 + i);
    }
    {
        let map = s.namespaces.read().unwrap();
        let st = &map["n"];
        assert!(st.log_key_changes <= 10, "changes={}", st.log_key_changes);
        assert!(st.log.len() <= 10);
        assert!(st.log_floor > 0);
    }
}

#[test]
fn namespace_creation_is_capped_and_strict_route_checks() {
    let s = state();
    for i in 0..300 {
        s.ensure_ns(&format!("ns{i}"));
    }
    assert_eq!(s.namespaces.read().unwrap().len(), MAX_NAMESPACES);
    assert!(!s.try_ensure_ns("overflow"));
    assert!(!s.try_ensure_ns_rotated("overflow2", 1000));
    assert!(!s.knows_ns("overflow"));
}

#[tokio::test]
async fn bf16_snapshot_is_cached_and_encoded_with_flags_and_crc() {
    let s = state();
    let h = vec![9u8; 32];
    let kid = kvs3_common::key::key_id(&h, 7).unwrap();
    let mut m = meta(&kid, "-");
    m.xxh3 = "aa".into();
    assert_eq!(s.publish("n", "i", &[m], 100), (1, 0));
    let b1 = s.snapshot_binary_bf16("n", 1000).await.unwrap();
    assert_eq!(&b1[..8], b"KVS3SNP2");
    assert_eq!(b1[8], 0b11);
    let crc = u32::from_le_bytes(b1[b1.len() - 4..].try_into().unwrap());
    assert_eq!(crc, crc32fast::hash(&b1[..b1.len() - 4]));
    assert!(s.bf16_caches.lock().unwrap().contains_key("n"));
    let b2 = s.snapshot_binary_bf16("n", 2000).await.unwrap();
    assert_eq!(b1, b2, "second request must use the cached bf16 bytes");
    // Shared decoder now accepts the kvcat bf16 format and exposes a shared
    // Filter::Bf16 that rejects truncation/bit flips.
    let decoded = decode_snapshot_bytes(&b1).unwrap();
    assert_eq!(decoded.seq, 1);
    assert_eq!(decoded.timeline, s.timeline.load(Ordering::Relaxed));
    match decoded.filter.as_ref().unwrap() {
        kvs3_common::snapfmt::Filter::Bf16(f) => {
            let raw = crate::bf16::key_to_id(&kid).unwrap();
            assert!(f.contains(&raw));
        }
        other => panic!("expected bf16 filter, got {}", other.kind()),
    }
    let mut flipped = b1.to_vec();
    let n = flipped.len();
    flipped[n - 10] ^= 1;
    assert!(decode_snapshot_bytes(&flipped).is_err());
    assert!(decode_snapshot_bytes(&b1[..b1.len() - 1]).is_err());
}

#[test]
fn delta_auto_window_keeps_ten_thousand_changes_and_batch_seq() {
    let mut cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    cfg.parsed_features.snapshot_mode = "auto".into();
    let s = KvcatState::new(cfg.clone(), None);
    // 4,096-object publish consumes exactly one seq/delta.
    let metas: Vec<ObjMeta> = (0..4096).map(|i| meta(&format!("b{i:05}"), "-")).collect();
    let (p, _, seq) = s.publish_with_seq("n", "i", &metas, 100);
    assert_eq!(p, 4096);
    assert_eq!(seq, 1);
    {
        let map = s.namespaces.read().unwrap();
        assert_eq!(map["n"].log.len(), 1);
        assert_eq!(map["n"].log.front().unwrap().adds.len(), 4096);
    }
    // 10,000 single-key changes stay inside the auto key-change window and
    // are all returned from since=0.
    let s2 = KvcatState::new(cfg, None);
    for i in 0..10_000u64 {
        let m = meta(&format!("k{i:05}"), "-");
        let _ = s2.publish("n", "i", std::slice::from_ref(&m), 200 + i);
    }
    {
        let map = s2.namespaces.read().unwrap();
        let st = &map["n"];
        assert!(
            st.log_key_changes <= 131_072,
            "changes={}",
            st.log_key_changes
        );
    }
    let d = s2.delta("n", 0).unwrap();
    assert_eq!(d.adds.len(), 10_000);
}

#[test]
fn publish_recently_purged_key_requires_claim_for_20s() {
    let s = state();
    assert_eq!(s.publish("n", "i", &[meta("p", "-")], 100).0, 1);
    {
        let mut map = s.namespaces.write().unwrap();
        let st = map.get_mut("n").unwrap();
        assert!(st.tombstone("p", 500));
        assert!(st.purge_at("p", 1000));
    }
    // Within 20 s of purge: unclaimed publish is rejected needs_claim.
    assert_eq!(s.publish("n", "i", &[meta("p", "-")], 5_000).0, 0);
    assert_eq!(
        s.metrics
            .publish_rejected_counts
            .lock()
            .unwrap()
            .get("needs_claim")
            .copied(),
        Some(1)
    );
    // After the 20 s cleared window a late publish is accepted again.
    assert_eq!(s.publish("n", "i", &[meta("p", "-")], 25_000).0, 1);
}
