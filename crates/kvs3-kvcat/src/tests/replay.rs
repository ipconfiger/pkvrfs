use super::*;

fn meta(k: &str) -> ObjMeta {
    ObjMeta {
        key: k.into(),
        len: 4,
        pos: 0,
        parent: "-".into(),
        class: "auto".into(),
        xxh3: "aa".into(),
        durability: String::new(),
        seg: String::new(),
        seg_off: 0,
        mac: String::new(),
    }
}

#[test]
fn replay_ring_timeline_and_durable() {
    let mut r = ReplayRing::new(8);
    r.on_ack("n", 5, 10, &[meta("a"), meta("b")]);
    r.on_ack("n", 5, 12, &[meta("c")]);
    r.on_ack("n", 6, 3, &[meta("d")]);
    // New timeline durable_seq on old timeline must not drop old entries.
    r.on_durable("n", 6, 100);
    assert_eq!(r.len(), 3); // same-timeline entry dropped, old timeline kept
    r.on_durable("n", 5, 10);
    assert_eq!(
        r.q.iter().map(|a| a.meta.key.as_str()).collect::<Vec<_>>(),
        vec!["c"]
    );
    // Switch timeline: replay old entries with seq > fork_seq only.
    let rep = r.on_timeline("n", 7, 11);
    assert_eq!(
        rep.iter().map(|m| m.key.as_str()).collect::<Vec<_>>(),
        vec!["c"]
    );
    assert_eq!(r.len(), 0); // old timeline entries taken for replay
}
