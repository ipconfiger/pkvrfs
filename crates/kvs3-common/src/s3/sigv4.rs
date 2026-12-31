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
    #[error("presigned request expired")]
    Expired,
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
    // YYYYMMDDTHHMMSSZ, parsed byte-wise so non-ASCII input can never split a
    // UTF-8 code point or slip through numeric parsing (e.g. "+013").
    let bad = || SigError::InvalidTimestamp(s.chars().take(32).collect::<String>());
    let b = s.as_bytes();
    if b.len() != 16 || b[8] != b'T' || b[15] != b'Z' {
        return Err(bad());
    }
    let num = |r: std::ops::Range<usize>| {
        b[r].iter().try_fold(0u64, |a, c| {
            c.is_ascii_digit().then(|| a * 10 + u64::from(c - b'0'))
        })
    };
    let (Some(y), Some(mo), Some(d), Some(h), Some(mi), Some(sec)) = (
        num(0..4),
        num(4..6),
        num(6..8),
        num(9..11),
        num(11..13),
        num(13..15),
    ) else {
        return Err(bad());
    };
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return Err(bad());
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

pub fn percent_decode_bytes(s: &[u8]) -> Vec<u8> {
    let hex = |c: u8| (c as char).to_digit(16).map(|v| v as u8);
    let (mut out, mut i) = (Vec::with_capacity(s.len()), 0);
    while i < s.len() {
        if s[i] == b'%' && i + 2 < s.len() {
            if let (Some(h), Some(l)) = (hex(s[i + 1]), hex(s[i + 2])) {
                out.push(h << 4 | l);
                i += 3;
                continue;
            }
        }
        // Illegal escapes are preserved verbatim (matching HEAD for valid input).
        out.push(s[i]);
        i += 1;
    }
    out
}

pub fn percent_decode(s: &str) -> String {
    String::from_utf8_lossy(&percent_decode_bytes(s.as_bytes())).into_owned()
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
    let date = amz_date.get(..8).unwrap_or(amz_date);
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
    let date = amz_date.get(..8).unwrap_or(amz_date);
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

/// Build a SigV4 query-string presigned request (AV-04). Returns the full
/// query string including `X-Amz-Signature`, valid for `expires_s` seconds from
/// `now_epoch`. The `GET`/`POST` request itself needs no Authorization header.
#[allow(clippy::too_many_arguments)]
pub fn presign_query(
    method: &str,
    path: &str,
    query: &str,
    authority: &str,
    creds: &Credentials,
    region: &str,
    service: &str,
    now_epoch: u64,
    expires_s: u32,
) -> Result<String, SigError> {
    let amz_date = amz_date_from_epoch(now_epoch);
    let date = &amz_date[..8];
    let scope = format!("{date}/{region}/{service}/aws4_request");
    let mut pairs: Vec<(String, String)> = Vec::new();
    for part in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = part.split_once('=').unwrap_or((part, ""));
        pairs.push((percent_decode(k), percent_decode(v)));
    }
    pairs.push(("X-Amz-Algorithm".into(), "AWS4-HMAC-SHA256".into()));
    pairs.push((
        "X-Amz-Credential".into(),
        format!("{}/{scope}", creds.access_key_id),
    ));
    pairs.push(("X-Amz-Date".into(), amz_date.clone()));
    pairs.push(("X-Amz-Expires".into(), expires_s.to_string()));
    pairs.push(("X-Amz-SignedHeaders".into(), "host".into()));
    let encoded_pairs: Vec<(String, String)> = pairs
        .iter()
        .map(|(k, v)| (uri_encode(k, true), uri_encode(v, true)))
        .collect();
    let qs = join_encoded_pairs(encoded_pairs);
    let mut headers = BTreeMap::new();
    headers.insert("host".to_string(), authority.to_string());
    let signed_names = ["host"];
    let key = signing_key_array(&creds.secret_access_key, date, region, service);
    let sig = compute_signature_core(
        method,
        path,
        &qs,
        &headers,
        &signed_names,
        "host",
        "UNSIGNED-PAYLOAD",
        &key,
        date,
        region,
        service,
        &amz_date,
    );
    Ok(format!("{qs}&X-Amz-Signature={sig}"))
}

/// Verify a query-string presigned request (AV-04) including expiry.
#[allow(clippy::too_many_arguments)]
pub fn verify_presigned_query(
    method: &str,
    path: &str,
    query: &str,
    authority: &str,
    creds: &Credentials,
    expected_region: &str,
    now_epoch: u64,
) -> Result<(), SigError> {
    let mut raw_parts: Vec<&str> = Vec::new();
    let mut params: BTreeMap<String, String> = BTreeMap::new();
    for part in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = part.split_once('=').unwrap_or((part, ""));
        let kd = percent_decode(k);
        if kd == "X-Amz-Signature" {
            continue;
        }
        params.insert(kd, percent_decode(v));
        raw_parts.push(part);
    }
    let alg = params
        .get("X-Amz-Algorithm")
        .ok_or(SigError::MissingHeader("X-Amz-Algorithm".into()))?;
    if alg != "AWS4-HMAC-SHA256" {
        return Err(SigError::InvalidAuth("bad algorithm".into()));
    }
    let amz_date = params
        .get("X-Amz-Date")
        .ok_or(SigError::MissingHeader("X-Amz-Date".into()))?;
    let ts = parse_amz_date(amz_date)?;
    let expires: u64 = params
        .get("X-Amz-Expires")
        .and_then(|s| s.parse().ok())
        .ok_or(SigError::MissingHeader("X-Amz-Expires".into()))?;
    if expires == 0 || expires > 604_800 {
        return Err(SigError::InvalidTimestamp(amz_date.clone()));
    }
    if now_epoch > ts.saturating_add(expires) {
        return Err(SigError::Expired);
    }
    if now_epoch.saturating_add(900) < ts {
        return Err(SigError::ClockSkew(ts as i64 - now_epoch as i64));
    }
    let cred = params
        .get("X-Amz-Credential")
        .ok_or(SigError::MissingHeader("X-Amz-Credential".into()))?;
    let parts: Vec<&str> = cred.split('/').collect();
    if parts.len() != 5 || parts[4] != "aws4_request" {
        return Err(SigError::InvalidAuth("bad credential scope".into()));
    }
    if parts[0] != creds.access_key_id || parts[2] != expected_region || parts[3] != "s3" {
        return Err(SigError::InvalidAuth("credential scope mismatch".into()));
    }
    if !amz_date.starts_with(parts[1]) {
        return Err(SigError::InvalidAuth("credential date mismatch".into()));
    }
    let signed_headers = params
        .get("X-Amz-SignedHeaders")
        .cloned()
        .unwrap_or_else(|| "host".into());
    if signed_headers != "host" {
        return Err(SigError::InvalidAuth("unexpected signed headers".into()));
    }
    let signature = params
        .get("X-Amz-Signature")
        .cloned()
        .or_else(|| {
            // X-Amz-Signature was skipped from params; recover it.
            query.split('&').find_map(|part| {
                let (k, v) = part.split_once('=').unwrap_or((part, ""));
                (percent_decode(k) == "X-Amz-Signature").then(|| percent_decode(v))
            })
        })
        .ok_or(SigError::MissingHeader("X-Amz-Signature".into()))?;
    let canonical = canonical_query(&raw_parts.join("&"));
    let mut headers = BTreeMap::new();
    headers.insert("host".to_string(), authority.to_string());
    let signed_names = ["host"];
    let key = signing_key_array(&creds.secret_access_key, parts[1], expected_region, "s3");
    let expected = compute_signature_core(
        method,
        path,
        &canonical,
        &headers,
        &signed_names,
        "host",
        "UNSIGNED-PAYLOAD",
        &key,
        parts[1],
        expected_region,
        "s3",
        amz_date,
    );
    if constant_time_eq(expected.as_bytes(), signature.as_bytes()) {
        Ok(())
    } else {
        Err(SigError::SignatureMismatch)
    }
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
#[path = "../tests/s3_sigv4.rs"]
mod tests;
