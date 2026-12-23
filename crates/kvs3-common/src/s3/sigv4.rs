use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use thiserror::Error;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum SigError {
    #[error("missing header: {0}")]
    MissingHeader(String),
    #[error("invalid authorization header: {0}")]
    InvalidAuth(String),
    #[error("signature mismatch")]
    SignatureMismatch,
    #[error("clock skew too large: {0}s")]
    ClockSkew(i64),
    #[error("invalid timestamp: {0}")]
    InvalidTimestamp(String),
    #[error("payload hash mismatch")]
    PayloadMismatch,
}

pub fn amz_date_from_epoch(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}{m:02}{d:02}T{hh:02}{mm:02}{ss:02}Z")
}

pub fn epoch_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn amz_date_now() -> String {
    amz_date_from_epoch(epoch_now())
}

pub fn parse_amz_date(s: &str) -> Result<u64, SigError> {
    // YYYYMMDDTHHMMSSZ
    if s.len() != 16 || !s.ends_with('Z') || &s[8..9] != "T" {
        return Err(SigError::InvalidTimestamp(s.to_string()));
    }
    let num = |a: usize, b: usize| -> Result<u64, SigError> {
        s[a..b]
            .parse::<u64>()
            .map_err(|_| SigError::InvalidTimestamp(s.to_string()))
    };
    let y = num(0, 4)?;
    let mo = num(4, 6)?;
    let d = num(6, 8)?;
    let h = num(9, 11)?;
    let mi = num(11, 13)?;
    let sec = num(13, 15)?;
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return Err(SigError::InvalidTimestamp(s.to_string()));
    }
    let days = days_from_civil(y as i64, mo as i64, d as i64);
    Ok((days.max(0) as u64) * 86400 + h * 3600 + mi * 60 + sec)
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + d as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe as i64 - 719468
}

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~')
}

fn push_uri_encode(out: &mut String, input: &str, encode_slash: bool) {
    for &b in input.as_bytes() {
        if is_unreserved(b) || (!encode_slash && b == b'/') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX_UPPER[(b >> 4) as usize] as char);
            out.push(HEX_UPPER[(b & 0x0f) as usize] as char);
        }
    }
}

/// RFC 3986 encoding; when encode_slash is false '/' is preserved.
pub fn uri_encode(input: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(input.len());
    push_uri_encode(&mut out, input, encode_slash);
    out
}

fn push_canonical_uri(out: &mut String, path: &str) {
    if path.is_empty() {
        out.push('/');
        return;
    }
    if !path.starts_with('/') {
        out.push('/');
    }
    push_uri_encode(out, path, false);
}

pub fn canonical_uri(path: &str) -> String {
    let mut out = String::with_capacity(path.len() + 1);
    push_canonical_uri(&mut out, path);
    out
}

fn join_encoded_pairs(mut pairs: Vec<(String, String)>) -> String {
    pairs.sort();
    let cap: usize = pairs
        .iter()
        .map(|(k, v)| k.len() + 1 + v.len())
        .sum::<usize>()
        + pairs.len().saturating_sub(1);
    let mut out = String::with_capacity(cap);
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        out.push_str(k);
        out.push('=');
        out.push_str(v);
    }
    out
}

/// Canonicalize a raw query string (already percent-encoded or not; decoded and re-encoded).
pub fn canonical_query(query: &str) -> String {
    if query.is_empty() {
        return String::new();
    }
    let mut pairs: Vec<(String, String)> = Vec::new();
    for part in query.split('&') {
        if part.is_empty() {
            continue;
        }
        let (k, v) = match part.split_once('=') {
            Some((k, v)) => (k, v),
            None => (part, ""),
        };
        let kd = percent_decode(k);
        let vd = percent_decode(v);
        pairs.push((uri_encode(&kd, true), uri_encode(&vd, true)));
    }
    join_encoded_pairs(pairs)
}

pub fn build_query(params: &[(&str, String)]) -> String {
    let pairs: Vec<(String, String)> = params
        .iter()
        .map(|(k, v)| (uri_encode(k, true), uri_encode(v, true)))
        .collect();
    join_encoded_pairs(pairs)
}

pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hmac_sha256_array(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    let out = mac.finalize().into_bytes();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

pub fn signing_key_array(secret: &str, date: &str, region: &str, service: &str) -> [u8; 32] {
    let mut k_date_input = String::with_capacity(4 + secret.len());
    k_date_input.push_str("AWS4");
    k_date_input.push_str(secret);
    let k_date = hmac_sha256_array(k_date_input.as_bytes(), date.as_bytes());
    let k_region = hmac_sha256_array(&k_date, region.as_bytes());
    let k_service = hmac_sha256_array(&k_region, service.as_bytes());
    hmac_sha256_array(&k_service, b"aws4_request")
}

pub fn signing_key(secret: &str, date: &str, region: &str, service: &str) -> Vec<u8> {
    signing_key_array(secret, date, region, service).to_vec()
}

fn all_lowercase(headers: &BTreeMap<String, String>) -> bool {
    headers
        .keys()
        .all(|k| !k.bytes().any(|b| b.is_ascii_uppercase()))
}

type LowerHeaders = BTreeMap<String, String>;

fn lowercase_headers(headers: &BTreeMap<String, String>) -> Option<LowerHeaders> {
    if all_lowercase(headers) {
        return None;
    }
    Some(
        headers
            .iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
            .collect(),
    )
}

fn append_canonical_headers<S: AsRef<str>>(
    out: &mut String,
    headers: &BTreeMap<String, String>,
    signed_names: &[S],
) {
    for name in signed_names {
        let name = name.as_ref();
        let value = headers.get(name).map(|s| s.as_str()).unwrap_or("");
        out.push_str(name);
        out.push(':');
        // Collapse internal whitespace runs to a single space without
        // allocating an intermediate Vec.
        let mut first = true;
        for tok in value.split_whitespace() {
            if !first {
                out.push(' ');
            }
            out.push_str(tok);
            first = false;
        }
        out.push('\n');
    }
}

fn signed_headers_join<S: AsRef<str>>(names: &[S]) -> String {
    let cap: usize =
        names.iter().map(|n| n.as_ref().len()).sum::<usize>() + names.len().saturating_sub(1);
    let mut out = String::with_capacity(cap);
    for (i, name) in names.iter().enumerate() {
        if i > 0 {
            out.push(';');
        }
        out.push_str(name.as_ref());
    }
    out
}

const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

fn push_hex(out: &mut String, bytes: &[u8]) {
    for &b in bytes {
        out.push(HEX_LOWER[(b >> 4) as usize] as char);
        out.push(HEX_LOWER[(b & 0x0f) as usize] as char);
    }
}

/// Signed header names for the given headers. Lowercase input maps (the hot
/// path) borrow all names without allocating; mixed-case input returns owned
/// lowercase names.
pub fn signed_header_names(headers: &BTreeMap<String, String>) -> Vec<std::borrow::Cow<'_, str>> {
    use std::borrow::Cow;
    if all_lowercase(headers) {
        // BTreeMap keeps keys unique and sorted, so the lowercase copy,
        // sort and dedup are all unnecessary.
        return headers
            .keys()
            .filter(|k| k.as_str() != "authorization")
            .map(|k| Cow::Borrowed(k.as_str()))
            .collect();
    }
    let mut names: Vec<Cow<'_, str>> = headers
        .keys()
        .map(|k| Cow::<str>::Owned(k.to_ascii_lowercase()))
        .filter(|k| k.as_ref() != "authorization")
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Compute the SigV4 signature from already-lowercased headers and
/// pre-joined signed header names (avoids duplicate lowercase map copies and
/// join allocations).
#[allow(clippy::too_many_arguments)]
fn compute_signature_core<S: AsRef<str>>(
    method: &str,
    path: &str,
    query: &str,
    lower_headers: &BTreeMap<String, String>,
    signed_names: &[S],
    signed_headers: &str,
    payload_hash: &str,
    key: &[u8; 32],
    date: &str,
    region: &str,
    service: &str,
    amz_date: &str,
) -> String {
    let cap = method.len()
        + path.len()
        + query.len()
        + payload_hash.len()
        + signed_headers.len()
        + 24
        + signed_names
            .iter()
            .map(|n| {
                let name = n.as_ref();
                name.len() + lower_headers.get(name).map(|v| v.len()).unwrap_or(0) + 2
            })
            .sum::<usize>();
    let mut canonical_request = String::with_capacity(cap);
    canonical_request.push_str(method);
    canonical_request.push('\n');
    push_canonical_uri(&mut canonical_request, path);
    canonical_request.push('\n');
    let canonical_query = canonical_query(query);
    canonical_request.push_str(&canonical_query);
    canonical_request.push('\n');
    append_canonical_headers(&mut canonical_request, lower_headers, signed_names);
    canonical_request.push('\n');
    canonical_request.push_str(signed_headers);
    canonical_request.push('\n');
    canonical_request.push_str(payload_hash);
    let digest = Sha256::digest(canonical_request.as_bytes());
    let mut string_to_sign = String::with_capacity(
        18 + amz_date.len() + date.len() + region.len() + service.len() + 16 + 65,
    );
    string_to_sign.push_str("AWS4-HMAC-SHA256\n");
    string_to_sign.push_str(amz_date);
    string_to_sign.push('\n');
    string_to_sign.push_str(date);
    string_to_sign.push('/');
    string_to_sign.push_str(region);
    string_to_sign.push('/');
    string_to_sign.push_str(service);
    string_to_sign.push_str("/aws4_request\n");
    push_hex(&mut string_to_sign, &digest);
    let sig = hmac_sha256_array(key, string_to_sign.as_bytes());
    let mut out = String::with_capacity(64);
    push_hex(&mut out, &sig);
    out
}

#[allow(clippy::too_many_arguments)]
pub fn compute_signature_with_key<S: AsRef<str>>(
    method: &str,
    path: &str,
    query: &str,
    headers: &BTreeMap<String, String>,
    signed_names: &[S],
    payload_hash: &str,
    key: &[u8; 32],
    date: &str,
    region: &str,
    service: &str,
    amz_date: &str,
) -> String {
    let lower_storage = lowercase_headers(headers);
    let lower: &BTreeMap<String, String> = lower_storage.as_ref().unwrap_or(headers);
    let signed_headers = signed_headers_join(signed_names);
    compute_signature_core(
        method,
        path,
        query,
        lower,
        signed_names,
        &signed_headers,
        payload_hash,
        key,
        date,
        region,
        service,
        amz_date,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn compute_signature<S: AsRef<str>>(
    method: &str,
    path: &str,
    query: &str,
    headers: &BTreeMap<String, String>,
    signed_names: &[S],
    payload_hash: &str,
    secret: &str,
    date: &str,
    region: &str,
    service: &str,
    amz_date: &str,
) -> String {
    let key = signing_key_array(secret, date, region, service);
    compute_signature_with_key(
        method,
        path,
        query,
        headers,
        signed_names,
        payload_hash,
        &key,
        date,
        region,
        service,
        amz_date,
    )
}

/// Sign a request in place, adding x-amz-date, x-amz-content-sha256 (if absent),
/// x-amz-security-token (when a session token is present) and Authorization.
#[allow(clippy::too_many_arguments)]
pub fn sign_request(
    method: &str,
    path: &str,
    query: &str,
    headers: &mut BTreeMap<String, String>,
    payload_hash: &str,
    creds: &Credentials,
    region: &str,
    service: &str,
    amz_date: &str,
) {
    let date = &amz_date[..8];
    let key = signing_key_array(&creds.secret_access_key, date, region, service);
    sign_request_with_key(
        method,
        path,
        query,
        headers,
        payload_hash,
        creds,
        region,
        service,
        amz_date,
        &key,
    );
}

/// Sign a request using a pre-computed signing key (per date/region/service).
#[allow(clippy::too_many_arguments)]
pub fn sign_request_with_key(
    method: &str,
    path: &str,
    query: &str,
    headers: &mut BTreeMap<String, String>,
    payload_hash: &str,
    creds: &Credentials,
    region: &str,
    service: &str,
    amz_date: &str,
    key: &[u8; 32],
) {
    let date = &amz_date[..8];
    if !headers.contains_key("x-amz-date") {
        headers.insert("x-amz-date".to_string(), amz_date.to_string());
    }
    if !headers.contains_key("x-amz-content-sha256") {
        headers.insert("x-amz-content-sha256".to_string(), payload_hash.to_string());
    }
    if let Some(tok) = &creds.session_token {
        headers.insert("x-amz-security-token".to_string(), tok.clone());
    }
    headers.remove("Authorization");
    headers.remove("authorization");
    let (signature, signed_headers) = {
        let lower_storage = lowercase_headers(headers);
        let lower: &BTreeMap<String, String> = lower_storage.as_ref().unwrap_or(headers);
        let signed_names: Vec<&str> = lower
            .keys()
            .map(|k| k.as_str())
            .filter(|k| *k != "authorization")
            .collect();
        let signed_headers = signed_headers_join(&signed_names);
        let signature = compute_signature_core(
            method,
            path,
            query,
            lower,
            &signed_names,
            &signed_headers,
            payload_hash,
            key,
            date,
            region,
            service,
            amz_date,
        );
        (signature, signed_headers)
    };
    let mut auth = String::with_capacity(
        48 + creds.access_key_id.len()
            + date.len()
            + region.len()
            + service.len()
            + signed_headers.len()
            + signature.len(),
    );
    auth.push_str("AWS4-HMAC-SHA256 Credential=");
    auth.push_str(&creds.access_key_id);
    auth.push('/');
    auth.push_str(date);
    auth.push('/');
    auth.push_str(region);
    auth.push('/');
    auth.push_str(service);
    auth.push_str("/aws4_request, SignedHeaders=");
    auth.push_str(&signed_headers);
    auth.push_str(", Signature=");
    auth.push_str(&signature);
    headers.insert("Authorization".to_string(), auth);
}

#[derive(Debug, Clone)]
pub struct ParsedAuth {
    pub access_key: String,
    pub date: String,
    pub region: String,
    pub service: String,
    pub signed_headers: Vec<String>,
    pub signature: String,
}

pub fn parse_auth_header(value: &str) -> Result<ParsedAuth, SigError> {
    let rest = value
        .strip_prefix("AWS4-HMAC-SHA256 ")
        .ok_or_else(|| SigError::InvalidAuth("bad algorithm".into()))?;
    let mut cred = None;
    let mut signed = None;
    let mut sig = None;
    for part in rest.split(',') {
        let part = part.trim();
        if let Some(v) = part.strip_prefix("Credential=") {
            cred = Some(v.to_string());
        } else if let Some(v) = part.strip_prefix("SignedHeaders=") {
            signed = Some(v.to_string());
        } else if let Some(v) = part.strip_prefix("Signature=") {
            sig = Some(v.to_string());
        }
    }
    let cred = cred.ok_or_else(|| SigError::InvalidAuth("missing Credential".into()))?;
    let signed = signed.ok_or_else(|| SigError::InvalidAuth("missing SignedHeaders".into()))?;
    let sig = sig.ok_or_else(|| SigError::InvalidAuth("missing Signature".into()))?;
    let parts: Vec<&str> = cred.split('/').collect();
    if parts.len() != 5 || parts[4] != "aws4_request" {
        return Err(SigError::InvalidAuth("bad credential scope".into()));
    }
    Ok(ParsedAuth {
        access_key: parts[0].to_string(),
        date: parts[1].to_string(),
        region: parts[2].to_string(),
        service: parts[3].to_string(),
        signed_headers: signed.split(';').map(|s| s.to_string()).collect(),
        signature: sig,
    })
}

/// Verify a SigV4 signed request. Header keys must be lowercase. Body is used
/// when x-amz-content-sha256 is not UNSIGNED-PAYLOAD. now_epoch allows tests to
/// pin the clock.
#[allow(clippy::too_many_arguments)]
pub fn verify_request(
    method: &str,
    path: &str,
    query: &str,
    headers: &BTreeMap<String, String>,
    body: &[u8],
    creds: &Credentials,
    expected_region: &str,
    now_epoch: u64,
    max_skew_s: u64,
) -> Result<ParsedAuth, SigError> {
    let lower_storage = lowercase_headers(headers);
    let lower: &BTreeMap<String, String> = lower_storage.as_ref().unwrap_or(headers);
    let auth_header = lower
        .get("authorization")
        .ok_or_else(|| SigError::MissingHeader("authorization".into()))?;
    let parsed = parse_auth_header(auth_header)?;
    if parsed.access_key != creds.access_key_id {
        return Err(SigError::InvalidAuth("unknown access key".into()));
    }
    if parsed.region != expected_region {
        return Err(SigError::InvalidAuth("region mismatch".into()));
    }
    if parsed.service != "s3" {
        return Err(SigError::InvalidAuth("service mismatch".into()));
    }
    let amz_date = lower
        .get("x-amz-date")
        .ok_or_else(|| SigError::MissingHeader("x-amz-date".into()))?;
    if !amz_date.starts_with(&parsed.date) {
        return Err(SigError::InvalidAuth("credential date mismatch".into()));
    }
    let ts = parse_amz_date(amz_date)?;
    let skew = (now_epoch as i64) - (ts as i64);
    if skew.unsigned_abs() > max_skew_s {
        return Err(SigError::ClockSkew(skew));
    }
    let payload_hash = lower
        .get("x-amz-content-sha256")
        .ok_or_else(|| SigError::MissingHeader("x-amz-content-sha256".into()))?;
    if payload_hash != "UNSIGNED-PAYLOAD" && payload_hash != &sha256_hex(body) {
        return Err(SigError::PayloadMismatch);
    }
    for name in &parsed.signed_headers {
        if !lower.contains_key(name) {
            return Err(SigError::MissingHeader(name.clone()));
        }
    }
    let key = signing_key_array(
        &creds.secret_access_key,
        &parsed.date,
        &parsed.region,
        &parsed.service,
    );
    let expected = compute_signature_with_key(
        method,
        path,
        query,
        lower,
        &parsed.signed_headers,
        payload_hash,
        &key,
        &parsed.date,
        &parsed.region,
        &parsed.service,
        amz_date,
    );
    if constant_time_eq(expected.as_bytes(), parsed.signature.as_bytes()) {
        Ok(parsed)
    } else {
        Err(SigError::SignatureMismatch)
    }
}

/// Split http(s) URL into (authority, path, query). Returns None for malformed URLs.
pub fn parse_url_parts(url: &str) -> Option<(String, String, String)> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    let (authority, path_query) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return None;
    }
    let (path, query) = match path_query.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (path_query.to_string(), String::new()),
    };
    Some((authority.to_string(), path, query))
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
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
            auth.contains(
                "Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
            ),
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
}
