use super::*;

#[test]
fn log_json_shape_truncation_and_rate_limit() {
    let logger = Logger::new("build123");
    let mut kv = BTreeMap::new();
    for i in 0..20 {
        kv.insert(format!("k{i}"), "x".repeat(100));
    }
    let rec = LogRecord {
        ts: 1,
        level: "info".into(),
        event: "ev".into(),
        ep: "e1".into(),
        msg: "m".repeat(400),
        kv,
        ..Default::default()
    };
    let line = logger.log(rec.clone(), 100).unwrap();
    let v: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(v["build_id"], "build123");
    assert!(v["msg"].as_str().unwrap().len() <= 256);
    assert_eq!(v["kv"].as_object().unwrap().len(), 12);
    // Same event/ep within 1 s is suppressed.
    assert!(logger.log(rec.clone(), 200).is_none());
    assert!(logger.log(rec.clone(), 300).is_none());
    let line2 = logger.log(rec.clone(), 1200).unwrap();
    let v2: serde_json::Value = serde_json::from_str(&line2).unwrap();
    assert_eq!(v2["suppressed"], 2);
}
