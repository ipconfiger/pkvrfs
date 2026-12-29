use super::*;
use kvs3_common::key::OffloadKey;
use std::collections::BTreeMap;

fn parent_key(n: u8) -> Vec<u8> {
    OffloadKey {
        block_hash: (0..32).map(|i| n.wrapping_add(i)).collect(),
        group_idx: 0,
    }
    .to_bytes()
}

fn good() -> (GetObject, String, String, Vec<u8>) {
    let body = vec![7u8; 8];
    let ns = "ns1234567890abcd";
    let key_id = "ab-g0";
    let mut headers = BTreeMap::new();
    headers.insert("content-length".into(), "8".into());
    headers.insert("x-amz-meta-kv-ns".into(), ns.into());
    headers.insert("x-amz-meta-kv-key".into(), key_id.into());
    headers.insert("x-amz-meta-kv-parent".into(), "-".into());
    headers.insert("x-amz-meta-kv-xxh3".into(), xxh3_hex(&body));
    (
        GetObject {
            status: 200,
            headers,
            body,
            chunked: false,
        },
        ns.into(),
        key_id.into(),
        Vec::new(),
    )
}

#[test]
fn all_success_conditions() {
    let (resp, ns, key, parent) = good();
    assert_eq!(verify_get(&resp, &ns, &key, &parent, 8, None), Ok(()));
    // Non-empty parent uses key id.
    let p = parent_key(5);
    let mut r = resp.clone();
    r.headers.insert(
        "x-amz-meta-kv-parent".into(),
        expected_parent_header(&p).unwrap(),
    );
    assert_eq!(verify_get(&r, &ns, &key, &p, 8, None), Ok(()));
    assert_eq!(expected_parent_header(&[]).unwrap(), "-");
    assert_eq!(
        expected_parent_header(&[1, 2]).unwrap_err(),
        VerifyReason::Parent
    );
    // MAC check.
    let mac_key = b"fleet-secret";
    let mut r = resp.clone();
    let mac = kv_mac_hex(mac_key, &ns, &key, &xxh3_hex(&resp.body));
    r.headers.insert("x-amz-meta-kv-mac".into(), mac);
    assert_eq!(verify_get(&r, &ns, &key, &parent, 8, Some(mac_key)), Ok(()));
    // MAC header without configured key is allowed if non-empty, rejected if empty.
    assert_eq!(verify_get(&r, &ns, &key, &parent, 8, None), Ok(()));
    r.headers.insert("x-amz-meta-kv-mac".into(), "".into());
    assert_eq!(
        verify_get(&r, &ns, &key, &parent, 8, None),
        Err(VerifyReason::Mac)
    );
}

#[test]
fn every_failure_reason() {
    let (base, ns, key, parent) = good();
    let mut r = base.clone();
    r.status = 404;
    assert_eq!(
        verify_get(&r, &ns, &key, &parent, 8, None),
        Err(VerifyReason::Status)
    );
    let mut r = base.clone();
    r.chunked = true;
    assert_eq!(
        verify_get(&r, &ns, &key, &parent, 8, None),
        Err(VerifyReason::Len)
    );
    let mut r = base.clone();
    r.headers.remove("content-length");
    assert_eq!(
        verify_get(&r, &ns, &key, &parent, 8, None),
        Err(VerifyReason::Len)
    );
    let mut r = base.clone();
    r.headers.insert("content-length".into(), "9".into());
    assert_eq!(
        verify_get(&r, &ns, &key, &parent, 8, None),
        Err(VerifyReason::Len)
    );
    let mut r = base.clone();
    r.headers.insert("x-amz-meta-kv-ns".into(), "other".into());
    assert_eq!(
        verify_get(&r, &ns, &key, &parent, 8, None),
        Err(VerifyReason::Ns)
    );
    let mut r = base.clone();
    r.headers.remove("x-amz-meta-kv-ns");
    assert_eq!(
        verify_get(&r, &ns, &key, &parent, 8, None),
        Err(VerifyReason::Ns)
    );
    let mut r = base.clone();
    r.headers.insert("x-amz-meta-kv-key".into(), "wrong".into());
    assert_eq!(
        verify_get(&r, &ns, &key, &parent, 8, None),
        Err(VerifyReason::Key)
    );
    let mut r = base.clone();
    r.headers
        .insert("x-amz-meta-kv-parent".into(), "other".into());
    assert_eq!(
        verify_get(&r, &ns, &key, &parent, 8, None),
        Err(VerifyReason::Parent)
    );
    let mut r = base.clone();
    r.headers.remove("x-amz-meta-kv-parent");
    assert_eq!(
        verify_get(&r, &ns, &key, &parent, 8, None),
        Err(VerifyReason::Parent)
    );
    let mut r = base.clone();
    r.body = vec![7u8; 7];
    assert_eq!(
        verify_get(&r, &ns, &key, &parent, 8, None),
        Err(VerifyReason::Len)
    );
    let mut r = base.clone();
    r.body[0] ^= 0xFF;
    assert_eq!(
        verify_get(&r, &ns, &key, &parent, 8, None),
        Err(VerifyReason::Xxh3)
    );
    let mut r = base.clone();
    r.headers.remove("x-amz-meta-kv-xxh3");
    assert_eq!(
        verify_get(&r, &ns, &key, &parent, 8, None),
        Err(VerifyReason::Xxh3)
    );
    let mut r = base.clone();
    r.headers.insert("x-amz-meta-kv-mac".into(), "bad".into());
    assert_eq!(
        verify_get(&r, &ns, &key, &parent, 8, Some(b"key")),
        Err(VerifyReason::Mac)
    );
    assert_eq!(VerifyReason::Status.as_str(), "status");
    assert_eq!(VerifyReason::Len.as_str(), "len");
    assert_eq!(VerifyReason::Ns.as_str(), "ns");
    assert_eq!(VerifyReason::Key.as_str(), "key");
    assert_eq!(VerifyReason::Parent.as_str(), "parent");
    assert_eq!(VerifyReason::Xxh3.as_str(), "xxh3");
    assert_eq!(VerifyReason::Mac.as_str(), "mac");
    assert_eq!(VerifyReason::Slot.as_str(), "slot");
}
