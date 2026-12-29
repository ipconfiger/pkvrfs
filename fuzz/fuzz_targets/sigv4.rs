#![no_main]

use std::collections::BTreeMap;

use kvs3_common::s3::sigv4::{
    canonical_query, parse_amz_date, parse_auth_header, parse_url_parts, percent_decode,
    sha256_hex, sign_request, uri_encode, verify_request, Credentials, SigError,
};
use libfuzzer_sys::fuzz_target;

/// Input layout: flip byte, then 10 NUL-separated fields:
/// method, path, query, access_key, secret, session_token, region, amz_date,
/// headers ("name: value" per line), payload bytes (the rest of the input).
struct Input {
    flip_byte: u8,
    method: String,
    path: String,
    query: String,
    access_key: String,
    secret: String,
    session_token: String,
    region: String,
    amz_date: String,
    headers_raw: String,
    payload: Vec<u8>,
}

fn decode(data: &[u8]) -> Input {
    let flip_byte = data.first().copied().unwrap_or(0);
    let chunks: Vec<&[u8]> = data
        .get(1..)
        .unwrap_or(&[])
        .splitn(10, |b| *b == 0)
        .collect();
    let s = |i: usize| -> String {
        chunks
            .get(i)
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default()
    };
    Input {
        flip_byte,
        method: s(0),
        path: s(1),
        query: s(2),
        access_key: s(3),
        secret: s(4),
        session_token: s(5),
        region: s(6),
        amz_date: s(7),
        headers_raw: s(8),
        payload: chunks.get(9).copied().unwrap_or(&[]).to_vec(),
    }
}

fn valid_header_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "authorization" | "x-amz-date" | "x-amz-content-sha256" | "x-amz-security-token"
    ) {
        return false;
    }
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fuzz_target!(|data: &[u8]| {
    let input = decode(data);

    // Byte-wise parsers must never panic on arbitrary strings (including
    // non-ASCII and malformed escapes).
    let _ = parse_amz_date(&input.amz_date);
    let _ = parse_auth_header(&input.amz_date);
    let _ = parse_auth_header(&input.path);
    let _ = parse_url_parts(&input.query);
    let _ = percent_decode(&input.path);
    let _ = percent_decode(&input.method);
    let _ = uri_encode(&input.path, input.flip_byte & 1 == 0);

    let c1 = canonical_query(&input.query);
    let c2 = canonical_query(&c1);
    assert_eq!(
        c1, c2,
        "canonical_query not idempotent for {:?}",
        input.query
    );

    let creds = Credentials {
        access_key_id: input.access_key.clone(),
        secret_access_key: input.secret.clone(),
        session_token: if input.session_token.is_empty() {
            None
        } else {
            Some(input.session_token.clone())
        },
    };

    let mut raw_headers = BTreeMap::new();
    for line in input.headers_raw.lines() {
        if let Some((k, v)) = line.split_once(':') {
            raw_headers.insert(k.to_string(), v.to_string());
        }
    }

    if let Ok(ts) = parse_amz_date(&input.amz_date) {
        // Fuzz the verification path with arbitrary headers too (result ignored).
        let _ = verify_request(
            &input.method,
            &input.path,
            &input.query,
            &raw_headers,
            &input.payload,
            &creds,
            &input.region,
            ts,
            900,
        );

        // The SigV4 Credential scope is slash/comma separated with no escaping;
        // arbitrary scope fields containing those separators cannot round-trip
        // through parse_auth_header, so only assert the sign/verify invariant
        // for representable scopes (the parser itself is fuzzed above).
        let scope_ok = |s: &str| !s.contains('/') && !s.contains(',');
        if !scope_ok(&input.access_key) || !scope_ok(&input.region) {
            return;
        }

        let mut headers = BTreeMap::new();
        for (k, v) in &raw_headers {
            if valid_header_name(k) {
                headers.insert(k.clone(), v.clone());
            }
        }
        let payload_hash = sha256_hex(&input.payload);
        sign_request(
            &input.method,
            &input.path,
            &input.query,
            &mut headers,
            &payload_hash,
            &creds,
            &input.region,
            "s3",
            &input.amz_date,
        );
        let parsed = verify_request(
            &input.method,
            &input.path,
            &input.query,
            &headers,
            &input.payload,
            &creds,
            &input.region,
            ts,
            900,
        )
        .expect("signed request must verify");
        assert_eq!(parsed.signature.len(), 64);
        let auth = headers
            .get("Authorization")
            .expect("sign_request inserts Authorization");
        assert!(auth.ends_with(&parsed.signature));

        // Flipping any signature byte must make verification fail.
        let mut sig = parsed.signature.clone().into_bytes();
        let idx = (input.flip_byte as usize) % sig.len();
        sig[idx] = if sig[idx] == b'0' { b'1' } else { b'0' };
        let flipped = String::from_utf8(sig).expect("hex signature");
        let prefix_len = auth.len() - parsed.signature.len();
        let mut auth2 = auth.clone();
        auth2.replace_range(prefix_len.., &flipped);
        let mut bad = headers.clone();
        bad.insert("Authorization".to_string(), auth2);
        let bad_res = verify_request(
            &input.method,
            &input.path,
            &input.query,
            &bad,
            &input.payload,
            &creds,
            &input.region,
            ts,
            900,
        );
        assert!(
            matches!(bad_res, Err(SigError::SignatureMismatch)),
            "flipped signature byte {idx} was accepted: {:?}",
            bad_res
        );
    }
});
