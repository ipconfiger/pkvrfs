use super::*;
use serde_json::json;

#[test]
fn unknown_fields_ignored_and_missing_fails() {
    let snap: Snapshot =
        serde_json::from_str(r#"{"ns":"n","seq":1,"keys":2,"filter":null,"extra":true}"#).unwrap();
    assert_eq!(snap.ns, "n");
    assert_eq!(snap.seq, 1);
    assert!(serde_json::from_str::<ObjMeta>(r#"{"key":"k"}"#).is_err());
}

#[test]
fn request_defaults_and_roundtrip() {
    let claim: ClaimRequest = serde_json::from_str(r#"{"owner":"i","keys":["k"]}"#).unwrap();
    assert_eq!(claim.ttl_s, 60);
    let hb: HeartbeatRequest = serde_json::from_str(r#"{"ns":"n"}"#).unwrap();
    assert_eq!(hb.read_weight, 1.0);
    assert_eq!(hb.epoch, None);
    let flags: FlagsRequest = serde_json::from_str(r#"{}"#).unwrap();
    assert_eq!(flags.read_enabled, None);
    let req = ReportRequest::default();
    assert!(req.frontier.is_empty());
    let resp = RegisterResponse {
        status: "ok".into(),
        ..Default::default()
    };
    assert!(!serde_json::to_string(&resp).unwrap().contains("fields"));
    let err = ErrorBody::new("bad", "x");
    assert_eq!(err.error, "bad");
    assert_eq!(ErrorBody::default().message, "");
}

#[test]
fn object_meta_serialization_shape() {
    let o = ObjMeta {
        key: "k".into(),
        len: 10,
        pos: 128,
        parent: "-".into(),
        class: "auto".into(),
        xxh3: "00".into(),
        durability: String::new(),
        seg: String::new(),
        seg_off: 0,
        mac: String::new(),
    };
    let v = serde_json::to_value(&o).unwrap();
    assert_eq!(v["key"], json!("k"));
    // Empty durability is omitted so old JSON shape is unchanged.
    assert!(v.get("durability").is_none());
    assert_eq!(o.clone(), serde_json::from_value(v.clone()).unwrap());
    // Legacy JSON without durability deserializes to empty/durable.
    let legacy: ObjMeta = serde_json::from_str(
        r#"{"key":"k","len":10,"pos":128,"parent":"-","class":"auto","xxh3":"00"}"#,
    )
    .unwrap();
    assert_eq!(legacy.durability, "");
    // Segment fields are omitted when empty/zero and default on old JSON.
    assert!(v.get("seg").is_none());
    assert!(v.get("seg_off").is_none());
    assert!(v.get("mac").is_none());
    assert_eq!(legacy.seg, "");
    assert_eq!(legacy.seg_off, 0);
    assert_eq!(legacy.mac, "");
    let seg_meta = ObjMeta {
        seg: "seg/ns/aa/bb/1-inst-job-0.seg".into(),
        seg_off: 4096,
        mac: "deadbeef".into(),
        ..legacy.clone()
    };
    let sv = serde_json::to_value(&seg_meta).unwrap();
    assert_eq!(sv["seg"], json!("seg/ns/aa/bb/1-inst-job-0.seg"));
    assert_eq!(sv["seg_off"], json!(4096));
    assert_eq!(sv["mac"], json!("deadbeef"));
    assert_eq!(seg_meta, serde_json::from_value(sv).unwrap());
    // Temp durability round-trips and serializes explicitly.
    let temp = ObjMeta {
        durability: "temp".into(),
        ..legacy.clone()
    };
    let tv = serde_json::to_value(&temp).unwrap();
    assert_eq!(tv["durability"], json!("temp"));
    assert_eq!(temp, serde_json::from_value(tv).unwrap());
    let d = Delta::default();
    assert_eq!(d.seq, 0);
    let s = Snapshot::default();
    assert!(s.filter.is_none());
    let t = TooFarBehind {
        error: "too_far_behind".into(),
        oldest_seq: 1,
    };
    assert_eq!(t.oldest_seq, 1);
    let pr = PublishResponse {
        published: 1,
        skipped: 0,
        seq: 7,
        timeline: 3,
    };
    assert_eq!(pr.published, 1);
    let fr = FrontierCount {
        key: "k".into(),
        count: 2,
    };
    assert_eq!(fr.count, 2);
    let rr = RetireResponse::default();
    assert_eq!(rr.tombstoned, 0);
    let er = EpochResponse {
        epoch: 3,
        generation: "g".into(),
    };
    assert_eq!(er.epoch, 3);
    let hr = HeartbeatResponse {
        read_grant_bytes_per_s: 1.0,
        write_grant_bytes_per_s: 2.0,
        read_enabled: true,
        write_enabled: false,
        epoch: 3,
        epoch_ok: true,
        share_ttl_s: 5,
        generation: "g".into(),
        read_link_bytes_per_s: 10.0,
        read_active_instances: 1,
        weights_version: None,
        read_offer_bytes_per_s: None,
        read_readers: None,
        get_permits: None,
        put_permits: None,
        timeline: 0,
        durable_seq: 0,
        leader: None,
    };
    assert!(hr.epoch_ok);
    let _ = AbsentReport {
        key: "k".into(),
        reason: "404".into(),
    };
    let _ = FrontierReport {
        key: "k".into(),
        req: "r".into(),
    };
    let _ = RegisterRequest {
        instance: "i".into(),
        descriptor: json!({}),
        ..Default::default()
    };
    let _ = ClaimResponse { results: vec![] };
    let _ = ReportResponse::default();
}

#[test]
fn segmap_request_response_roundtrip() {
    let req: SegMapRequest = serde_json::from_str(r#"{"keys":["a","b"]}"#).unwrap();
    assert_eq!(req.keys, vec!["a".to_string(), "b".to_string()]);
    let empty_req: SegMapRequest = serde_json::from_str("{}").unwrap();
    assert!(empty_req.keys.is_empty());
    let resp = SegMapResponse {
        entries: vec![SegMapEntry {
            key: "a".into(),
            seg: "seg/ns/aa/bb/1-inst-job-0.seg".into(),
            seg_off: 64,
            xxh3: "0011223344556677".into(),
            mac: "ff".into(),
            durability: "temp".into(),
        }],
    };
    let v = serde_json::to_value(&resp).unwrap();
    assert_eq!(v["entries"][0]["key"], json!("a"));
    assert_eq!(v["entries"][0]["seg_off"], json!(64));
    assert_eq!(v["entries"][0]["durability"], json!("temp"));
    assert_eq!(resp, serde_json::from_value(v).unwrap());
    // Empty response serializes with an empty entries array.
    let ev = serde_json::to_value(SegMapResponse::default()).unwrap();
    assert_eq!(ev["entries"], json!([]));
    // Legacy/minimal entry JSON defaults optional fields.
    let e: SegMapEntry = serde_json::from_str(r#"{"key":"k","seg":"s","seg_off":0}"#).unwrap();
    assert!(e.xxh3.is_empty());
    assert!(e.mac.is_empty());
    assert!(e.durability.is_empty());
}

#[test]
fn delta_tentative_defaults_and_roundtrip() {
    // Old JSON without the tentative field still deserializes.
    let old: Delta = serde_json::from_str(r#"{"seq":4,"adds":[],"removes":["k"]}"#).unwrap();
    assert_eq!(old.seq, 4);
    assert!(old.tentative.is_empty());
    // Empty tentative is omitted from serialized JSON.
    let empty = serde_json::to_string(&old).unwrap();
    assert!(!empty.contains("tentative"));
    // Non-empty tentative round-trips.
    let d = Delta {
        seq: 5,
        adds: vec![],
        removes: vec![],
        tentative: vec![TentativeKey {
            key: "k".into(),
            ttl_ms: 1500,
            owner16: String::new(),
            eta_ms: 0,
            rows: 1,
            last16: String::new(),
            last_eta_ms: 0,
        }],
        timeline: 0,
    };
    let v = serde_json::to_value(&d).unwrap();
    assert_eq!(v["tentative"][0]["key"], json!("k"));
    assert_eq!(v["tentative"][0]["ttl_ms"], json!(1500));
    assert_eq!(d.clone(), serde_json::from_value(v).unwrap());
}

#[test]
fn c075_proto_wire_roundtrip_and_legacy_defaults() {
    use crate::proto::*;
    // Segmented TentativeKey consumes all §3.4 fields; omitting them keeps
    // legacy defaults (rows=1, eta unknown).
    let jav = r#"{"results":["granted"]}"#;
    let _: Value = serde_json::from_str(jav).unwrap();
    let seg: TentativeKey = serde_json::from_str(
        r#"{"key":"k","ttl_ms":5000,"owner16":"abcd","eta_ms":250,"rows":3,"last16":"0011223344556677","last_eta_ms":300}"#,
    )
    .unwrap();
    assert_eq!(seg.owner16, "abcd");
    assert_eq!(seg.rows, 3);
    assert_eq!(seg.eta_ms, 250);
    assert_eq!(seg.last16, "0011223344556677");
    assert_eq!(seg.last_eta_ms, 300);
    let old: TentativeKey = serde_json::from_str(r#"{"key":"k","ttl_ms":100}"#).unwrap();
    assert_eq!(old.rows, 1);
    assert_eq!(old.eta_ms, 0);
    assert_eq!(old.owner16, "");

    let delta = Delta {
        seq: 9,
        adds: vec![],
        removes: vec![],
        tentative: vec![seg],
        timeline: 4,
    };
    let s = serde_json::to_string(&delta).unwrap();
    let back: Delta = serde_json::from_str(&s).unwrap();
    assert_eq!(back, delta);
    assert_eq!(back.timeline, 4);

    let pr = PublishResponse {
        published: 1,
        skipped: 2,
        seq: 7,
        timeline: 3,
    };
    let back: PublishResponse = serde_json::from_str(&serde_json::to_string(&pr).unwrap()).unwrap();
    assert_eq!(back, pr);
    let old_pr: PublishResponse = serde_json::from_str(r#"{"published":1,"skipped":0}"#).unwrap();
    assert_eq!((old_pr.seq, old_pr.timeline), (0, 0));

    let hb = HeartbeatResponse {
        epoch_ok: true,
        read_enabled: true,
        write_enabled: true,
        epoch: 1,
        generation: "g".into(),
        share_ttl_s: 5,
        read_grant_bytes_per_s: 1.0,
        write_grant_bytes_per_s: 2.0,
        read_link_bytes_per_s: 3.0,
        read_active_instances: 1,
        weights_version: Some("v".into()),
        read_offer_bytes_per_s: Some(4.0),
        read_readers: Some(2),
        get_permits: Some(3),
        put_permits: Some(4),
        timeline: 5,
        durable_seq: 6,
        leader: Some("l".into()),
    };
    let back: HeartbeatResponse =
        serde_json::from_str(&serde_json::to_string(&hb).unwrap()).unwrap();
    assert_eq!(back, hb);
    let old_hb: HeartbeatResponse = serde_json::from_str(
        r#"{"epoch_ok":true,"read_enabled":true,"write_enabled":true,"epoch":1,"generation":"g","share_ttl_s":5,"read_grant_bytes_per_s":1.0,"write_grant_bytes_per_s":2.0}"#,
    )
    .unwrap();
    assert_eq!(old_hb.timeline, 0);
    assert_eq!(old_hb.get_permits, None);

    let rr: RetireResponse = serde_json::from_str(r#"{"tombstoned":2}"#).unwrap();
    assert_eq!((rr.tombstoned, rr.seq, rr.durable), (2, 0, 0));
    let cr: ClaimRequest =
        serde_json::from_str(r#"{"owner":"o","ns":"n","keys":["k"],"boot_id":"b","est_ms":42}"#)
            .unwrap();
    assert_eq!(cr.boot_id, "b");
    assert_eq!(cr.est_ms, 42);
}
