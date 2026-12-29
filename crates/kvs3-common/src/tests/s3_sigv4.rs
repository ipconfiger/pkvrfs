use super::*;

fn creds() -> Credentials {
    Credentials {
        access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
        secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
        session_token: None,
    }
}

#[test]
fn aws_docs_get_object_vector() {
    let mut headers = BTreeMap::new();
    headers.insert(
        "host".to_string(),
        "examplebucket.s3.amazonaws.com".to_string(),
    );
    headers.insert("range".to_string(), "bytes=0-9".to_string());
    headers.insert(
        "x-amz-content-sha256".to_string(),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".to_string(),
    );
    headers.insert("x-amz-date".to_string(), "20130524T000000Z".to_string());
    let payload = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    sign_request(
        "GET",
        "/test.txt",
        "",
        &mut headers,
        payload,
        &creds(),
        "us-east-1",
        "s3",
        "20130524T000000Z",
    );
    let auth = headers.get("Authorization").unwrap();
    assert!(
        auth.contains("Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"),
        "{auth}"
    );
    assert!(auth.contains("SignedHeaders=host;range;x-amz-content-sha256;x-amz-date"));
}

#[test]
fn dates_roundtrip_and_format() {
    assert_eq!(amz_date_from_epoch(0), "19700101T000000Z");
    assert_eq!(amz_date_from_epoch(1369353600), "20130524T000000Z");
    assert_eq!(parse_amz_date("20130524T000000Z").unwrap(), 1369353600);
    assert_eq!(
        amz_date_from_epoch(parse_amz_date("20261220T235959Z").unwrap()),
        "20261220T235959Z"
    );
    for bad in [
        "",
        "20130524",
        "20130524X000000Z",
        "20131324T000000Z",
        "20130524T250000Z",
        "a30524T000000Z",
    ] {
        assert!(
            matches!(parse_amz_date(bad), Err(SigError::InvalidTimestamp(_))),
            "{bad}"
        );
    }
}

#[test]
fn uri_and_query_encoding() {
    assert_eq!(uri_encode("a b/c~d", true), "a%20b%2Fc~d");
    assert_eq!(uri_encode("/a b/c", false), "/a%20b/c");
    assert_eq!(canonical_uri(""), "/");
    assert_eq!(canonical_uri("a/b"), "/a/b");
    assert_eq!(canonical_query("b=2&a=1&a=0&flag"), "a=0&a=1&b=2&flag=");
    assert_eq!(canonical_query(""), "");
    assert_eq!(canonical_query("x=%2F%20&y=1"), "x=%2F%20&y=1");
    assert_eq!(canonical_query("z=%zz"), "z=%25zz");
    assert_eq!(
        build_query(&[("list-type", "2".into()), ("prefix", "kv/".into())]),
        "list-type=2&prefix=kv%2F"
    );
}

#[test]
fn sign_then_verify_roundtrip() {
    let now = 1797000000u64;
    let amz = amz_date_from_epoch(now);
    let mut headers = BTreeMap::new();
    headers.insert("host".to_string(), "127.0.0.1:9100".to_string());
    headers.insert("x-amz-meta-kv-ns".to_string(), "abc".to_string());
    headers.insert(
        "content-type".to_string(),
        "application/octet-stream".to_string(),
    );
    sign_request(
        "PUT",
        "/bucket/kv/key",
        "x=1",
        &mut headers,
        "UNSIGNED-PAYLOAD",
        &creds(),
        "us-east-1",
        "s3",
        &amz,
    );
    let body = b"hello";
    let parsed = verify_request(
        "PUT",
        "/bucket/kv/key",
        "x=1",
        &headers,
        body,
        &creds(),
        "us-east-1",
        now + 10,
        900,
    )
    .unwrap();
    assert_eq!(parsed.access_key, creds().access_key_id);
    let mut bad = headers.clone();
    bad.insert("x-amz-meta-kv-ns".into(), "evil".into());
    assert_eq!(
        verify_request(
            "PUT",
            "/bucket/kv/key",
            "x=1",
            &bad,
            body,
            &creds(),
            "us-east-1",
            now,
            900
        )
        .unwrap_err(),
        SigError::SignatureMismatch
    );
    assert_eq!(
        verify_request(
            "PUT",
            "/bucket/kv/other",
            "x=1",
            &headers,
            body,
            &creds(),
            "us-east-1",
            now,
            900
        )
        .unwrap_err(),
        SigError::SignatureMismatch
    );
    assert!(matches!(
        verify_request(
            "PUT",
            "/bucket/kv/key",
            "x=1",
            &headers,
            body,
            &creds(),
            "us-east-1",
            now + 1000,
            900
        ),
        Err(SigError::ClockSkew(_))
    ));
    let other = Credentials {
        access_key_id: "AKIAOTHER".into(),
        ..creds()
    };
    assert!(matches!(
        verify_request(
            "PUT",
            "/bucket/kv/key",
            "x=1",
            &headers,
            body,
            &other,
            "us-east-1",
            now,
            900
        ),
        Err(SigError::InvalidAuth(_))
    ));
    let sc = Credentials {
        session_token: Some("tok".into()),
        ..creds()
    };
    let mut h2 = BTreeMap::new();
    h2.insert("host".into(), "h".into());
    sign_request(
        "GET",
        "/b/k",
        "",
        &mut h2,
        "UNSIGNED-PAYLOAD",
        &sc,
        "us-east-1",
        "s3",
        &amz,
    );
    assert_eq!(h2.get("x-amz-security-token").unwrap(), "tok");
    verify_request("GET", "/b/k", "", &h2, b"", &sc, "us-east-1", now, 900).unwrap();
}

#[test]
fn verify_payload_hash_and_errors() {
    let now = 1797000000u64;
    let amz = amz_date_from_epoch(now);
    let body = b"body";
    let hash = sha256_hex(body);
    let mut headers = BTreeMap::new();
    headers.insert("Host".into(), "h".into());
    sign_request(
        "PUT",
        "/b/k",
        "",
        &mut headers,
        &hash,
        &creds(),
        "us-east-1",
        "s3",
        &amz,
    );
    let lower: BTreeMap<String, String> = headers
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
        .collect();
    verify_request(
        "PUT",
        "/b/k",
        "",
        &lower,
        body,
        &creds(),
        "us-east-1",
        now,
        900,
    )
    .unwrap();
    assert_eq!(
        verify_request(
            "PUT",
            "/b/k",
            "",
            &lower,
            b"tampered",
            &creds(),
            "us-east-1",
            now,
            900
        )
        .unwrap_err(),
        SigError::PayloadMismatch
    );
    let mut h = lower.clone();
    h.remove("authorization");
    assert!(matches!(
        verify_request("PUT", "/b/k", "", &h, body, &creds(), "us-east-1", now, 900),
        Err(SigError::MissingHeader(_))
    ));
    let mut h = lower.clone();
    h.remove("x-amz-date");
    assert!(matches!(
        verify_request("PUT", "/b/k", "", &h, body, &creds(), "us-east-1", now, 900),
        Err(SigError::MissingHeader(_))
    ));
    let mut h = lower.clone();
    h.remove("x-amz-content-sha256");
    assert!(matches!(
        verify_request("PUT", "/b/k", "", &h, body, &creds(), "us-east-1", now, 900),
        Err(SigError::MissingHeader(_))
    ));
    let mut h = lower.clone();
    h.insert(
        "authorization".into(),
        "AWS4-HMAC-SHA256 Credential=a, SignedHeaders=host, Signature=b".into(),
    );
    assert!(matches!(
        verify_request("PUT", "/b/k", "", &h, body, &creds(), "us-east-1", now, 900),
        Err(SigError::InvalidAuth(_))
    ));
}

#[test]
fn auth_parse_errors() {
    for bad in [
        "Basic x",
        "AWS4-HMAC-SHA256 Credential=a, SignedHeaders=host",
        "AWS4-HMAC-SHA256 Credential=bad, SignedHeaders=host, Signature=x",
        "AWS4-HMAC-SHA256 Credential=a/b/c/d/e/f, SignedHeaders=host, Signature=x",
    ] {
        assert!(parse_auth_header(bad).is_err(), "{bad}");
    }
    let mut headers = BTreeMap::new();
    headers.insert("host".into(), "h".into());
    let amz = amz_date_from_epoch(1797000000);
    sign_request(
        "GET",
        "/",
        "",
        &mut headers,
        "UNSIGNED-PAYLOAD",
        &creds(),
        "eu-west-1",
        "s3",
        &amz,
    );
    assert!(matches!(
        verify_request(
            "GET",
            "/",
            "",
            &headers,
            b"",
            &creds(),
            "us-east-1",
            1797000000,
            900
        ),
        Err(SigError::InvalidAuth(_))
    ));
    let mut h = headers.clone();
    h.insert("authorization".into(), "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130101/eu-west-1/s3/aws4_request, SignedHeaders=host, Signature=x".into());
    assert!(matches!(
        verify_request(
            "GET",
            "/",
            "",
            &h,
            b"",
            &creds(),
            "eu-west-1",
            1797000000,
            900
        ),
        Err(SigError::InvalidAuth(_))
    ));
    let mut h = headers.clone();
    h.insert("authorization".into(), "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/19700101/eu-west-1/sqs/aws4_request, SignedHeaders=host, Signature=x".into());
    assert!(matches!(
        verify_request(
            "GET",
            "/",
            "",
            &h,
            b"",
            &creds(),
            "eu-west-1",
            1797000000,
            900
        ),
        Err(SigError::InvalidAuth(_))
    ));
}

#[test]
fn constant_time_eq_works() {
    assert!(constant_time_eq(b"abc", b"abc"));
    assert!(!constant_time_eq(b"abc", b"abd"));
    assert!(!constant_time_eq(b"abc", b"ab"));
}

#[test]
fn precomputed_key_and_lowercase_shortcuts_match() {
    let secret = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
    let key_arr = signing_key_array(secret, "20130524", "us-east-1", "s3");
    assert_eq!(signing_key(secret, "20130524", "us-east-1", "s3"), key_arr);
    let mut headers = BTreeMap::new();
    headers.insert("host".into(), "examplebucket.s3.amazonaws.com".into());
    headers.insert("range".into(), "bytes=0-9".into());
    headers.insert(
        "x-amz-content-sha256".into(),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into(),
    );
    headers.insert("x-amz-date".into(), "20130524T000000Z".into());
    let names = signed_header_names(&headers);
    assert_eq!(
        names.iter().map(|s| s.as_ref()).collect::<Vec<_>>(),
        vec!["host", "range", "x-amz-content-sha256", "x-amz-date"]
    );
    assert!(names
        .iter()
        .all(|n| matches!(n, std::borrow::Cow::Borrowed(_))));
    let sig_a = compute_signature(
        "GET",
        "/test.txt",
        "",
        &headers,
        &names,
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        secret,
        "20130524",
        "us-east-1",
        "s3",
        "20130524T000000Z",
    );
    let sig_b = compute_signature_with_key(
        "GET",
        "/test.txt",
        "",
        &headers,
        &names,
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        &key_arr,
        "20130524",
        "us-east-1",
        "s3",
        "20130524T000000Z",
    );
    assert_eq!(sig_a, sig_b);
    // Mixed-case headers go through the lowercase copy path and produce
    // the same signature as the lowercase map.
    let mut mixed = BTreeMap::new();
    mixed.insert("Host".into(), "examplebucket.s3.amazonaws.com".into());
    mixed.insert("Range".into(), "  bytes=0-9  ".into());
    mixed.insert(
        "X-Amz-Content-Sha256".into(),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".into(),
    );
    mixed.insert("X-Amz-Date".into(), "20130524T000000Z".into());
    assert_eq!(
        signed_header_names(&mixed)
            .iter()
            .map(|s| s.as_ref())
            .collect::<Vec<_>>(),
        vec!["host", "range", "x-amz-content-sha256", "x-amz-date"]
    );
    let sig_mixed = compute_signature(
        "GET",
        "/test.txt",
        "",
        &mixed,
        &names,
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        secret,
        "20130524",
        "us-east-1",
        "s3",
        "20130524T000000Z",
    );
    assert_eq!(sig_mixed, sig_a);
    // sign_request_with_key matches sign_request and does not overwrite
    // existing x-amz-date/x-amz-content-sha256.
    let mut h1 = headers.clone();
    let mut h2 = headers.clone();
    let amz = "20130524T000000Z";
    sign_request(
        "GET",
        "/test.txt",
        "",
        &mut h1,
        "UNSIGNED-PAYLOAD",
        &creds(),
        "us-east-1",
        "s3",
        amz,
    );
    sign_request_with_key(
        "GET",
        "/test.txt",
        "",
        &mut h2,
        "UNSIGNED-PAYLOAD",
        &creds(),
        "us-east-1",
        "s3",
        amz,
        &key_arr,
    );
    assert_eq!(h1.get("Authorization"), h2.get("Authorization"));
}

// EN08-1: non-ASCII timestamps must be rejected without splitting a code point,
// and non-ASCII percent escapes must be left byte-for-byte intact.
#[test]
fn en08_1_non_ascii_timestamp_and_percent_escape() {
    assert!(matches!(
        parse_amz_date("20130524é00000Z"),
        Err(SigError::InvalidTimestamp(_))
    ));
    assert_eq!(percent_decode("%aé"), "%aé");
    assert_eq!(percent_decode_bytes(b"%a\xC3\xA9"), b"%a\xC3\xA9");
    // A truncated escape at end of input is also preserved.
    assert_eq!(percent_decode("%a"), "%a");
    assert_eq!(percent_decode("%"), "%");
}

// EN08-2: leading '+' must not be accepted as a date digit or a hex digit.
#[test]
fn en08_2_plus_sign_not_accepted() {
    assert!(matches!(
        parse_amz_date("+0130524T000000Z"),
        Err(SigError::InvalidTimestamp(_))
    ));
    assert_eq!(percent_decode("%+f"), "%+f");
    assert_eq!(percent_decode("%+F"), "%+F");
    assert_eq!(percent_decode_bytes(b"%+f"), b"%+f");
    // Valid escapes still decode, mixed case included.
    assert_eq!(percent_decode("%2f%2F%41"), "//A");
}
