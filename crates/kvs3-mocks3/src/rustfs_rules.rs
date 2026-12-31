//! RustFS-compatible object name validation and error response shapes.
pub fn validate_object_name(key: &str) -> Result<(), (u16, String)> {
    if key.is_empty() || key.len() > 1024 {
        return Err((400, "InvalidObjectName".to_string()));
    }
    if key.starts_with('/') || key.contains("//") {
        return Err((400, "InvalidObjectName".to_string()));
    }
    if key.contains('\0') {
        return Err((400, "InvalidObjectName".to_string()));
    }
    if key.split('/').any(|seg| seg == "." || seg == "..") {
        return Err((400, "InvalidObjectName".to_string()));
    }
    Ok(())
}

pub fn error_code_for_status(status: u16) -> &'static str {
    match status {
        400 => "InvalidRequest",
        403 => "AccessDenied",
        404 => "NoSuchKey",
        409 => "Conflict",
        412 => "PreconditionFailed",
        500 => "InternalError",
        501 => "NotImplemented",
        503 => "SlowDown",
        _ => "Error",
    }
}

pub fn error_message(code: &str, _key: &str) -> String {
    match code {
        "NoSuchKey" => "The specified key does not exist.".to_string(),
        "NoSuchBucket" => "The specified bucket does not exist.".to_string(),
        "NoSuchUpload" => "The specified multipart upload does not exist.".to_string(),
        "InvalidObjectName" => "The object name is invalid.".to_string(),
        "AccessDenied" => "Access Denied".to_string(),
        "PreconditionFailed" => "At least one of the pre-conditions you specified did not hold.".to_string(),
        "NotImplemented" => "A header you provided implies functionality that is not implemented.".to_string(),
        "InvalidPart" => "One or more of the specified parts could not be found.".to_string(),
        "InvalidRange" => "The requested range is not satisfiable.".to_string(),
        "SlowDown" => "Please reduce your request rate.".to_string(),
        "InvalidRequest" => "Invalid Request".to_string(),
        "MalformedXML" => "The XML you provided was not well-formed or did not validate against our published schema.".to_string(),
        other => format!("Error: {other}"),
    }
}

pub fn error_xml(code: &str, message: &str, key: Option<&str>, request_id: &str) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error>");
    out.push_str(&format!("<Code>{}</Code>", xml_escape(code)));
    out.push_str(&format!("<Message>{}</Message>", xml_escape(message)));
    if let Some(k) = key {
        out.push_str(&format!("<Key>{}</Key>", xml_escape(k)));
    }
    out.push_str(&format!(
        "<RequestId>{}</RequestId></Error>",
        xml_escape(request_id)
    ));
    out
}

/// Convert epoch milliseconds to S3 LastModified (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
pub fn format_last_modified(ms: u64) -> String {
    let secs = ms / 1000;
    let millis = ms % 1000;
    let days = secs / 86400;
    let rem = secs % 86400;
    let (h, mi, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days as i64 + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{millis:03}Z")
}

pub fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn list_xml(
    bucket: &str,
    entries: &[(String, u64, String)],
    next_token: Option<&str>,
    prefix: &str,
    max_keys: usize,
) -> String {
    let rows: Vec<(String, u64, String, u64)> = entries
        .iter()
        .map(|(k, s, e)| (k.clone(), *s, e.clone(), 0))
        .collect();
    list_xml_full(bucket, &rows, &[], next_token, prefix, max_keys)
}

pub fn list_xml_full(
    bucket: &str,
    entries: &[(String, u64, String, u64)],
    common_prefixes: &[String],
    next_token: Option<&str>,
    prefix: &str,
    max_keys: usize,
) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListBucketResult>");
    out.push_str(&format!(
        "<Name>{}</Name><Prefix>{}</Prefix><KeyCount>{}</KeyCount>",
        xml_escape(bucket),
        xml_escape(prefix),
        entries.len() + common_prefixes.len()
    ));
    out.push_str(&format!(
        "<MaxKeys>{}</MaxKeys><IsTruncated>{}</IsTruncated>",
        max_keys,
        next_token.is_some()
    ));
    for (key, size, etag, last_modified_ms) in entries {
        out.push_str(&format!(
            "<Contents><Key>{}</Key><Size>{}</Size><ETag>&quot;{}&quot;</ETag><LastModified>{}</LastModified></Contents>",
            xml_escape(key),
            size,
            xml_escape(etag),
            format_last_modified(*last_modified_ms)
        ));
    }
    for cp in common_prefixes {
        out.push_str(&format!(
            "<CommonPrefixes><Prefix>{}</Prefix></CommonPrefixes>",
            xml_escape(cp)
        ));
    }
    if let Some(t) = next_token {
        out.push_str(&format!(
            "<NextContinuationToken>{}</NextContinuationToken>",
            xml_escape(t)
        ));
    }
    out.push_str("</ListBucketResult>");
    out
}

pub fn delete_result_xml(deleted: &[String]) -> String {
    delete_result_xml_entries(deleted, &[], false)
}

pub struct DeleteError {
    pub key: String,
    pub code: String,
    pub message: String,
}

pub fn delete_result_xml_entries(
    deleted: &[String],
    errors: &[DeleteError],
    quiet: bool,
) -> String {
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?><DeleteResult>");
    if !quiet {
        for k in deleted {
            out.push_str(&format!("<Deleted><Key>{}</Key></Deleted>", xml_escape(k)));
        }
    }
    for e in errors {
        out.push_str(&format!(
            "<Error><Key>{}</Key><Code>{}</Code><Message>{}</Message></Error>",
            xml_escape(&e.key),
            xml_escape(&e.code),
            xml_escape(&e.message)
        ));
    }
    out.push_str("</DeleteResult>");
    out
}

pub fn strip_meta_prefix(name: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    lower.strip_prefix("x-amz-meta-").map(|s| s.to_string())
}

/// Golden mocks3 error-body shape (MS-06 sample files).  These are not
/// RustFS recordings; real RustFS 1.1.0 responses are captured by
/// tests/mocks3/record_fixtures.py into tests/mocks3/fixtures/recorded and
/// compared against mocks3 by tests/mocks3/test_recorded_fixtures.py.
pub const SAMPLE_404_BODY: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>NoSuchKey</Code><Message>The specified key does not exist.</Message><Key>kv/ns/a/b/k.kv</Key><RequestId>REQUEST_ID</RequestId></Error>";
pub const SAMPLE_BAD_NAME_BODY: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><Error><Code>InvalidObjectName</Code><Message>The object name is invalid.</Message><Key>/bad//key</Key><RequestId>REQUEST_ID</RequestId></Error>";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_name_rules() {
        assert!(validate_object_name("kv/ns/aa/bb/key-g0.kv").is_ok());
        assert_eq!(
            validate_object_name("/leading"),
            Err((400, "InvalidObjectName".into()))
        );
        assert_eq!(
            validate_object_name("a//b"),
            Err((400, "InvalidObjectName".into()))
        );
        assert_eq!(
            validate_object_name("a\0b"),
            Err((400, "InvalidObjectName".into()))
        );
        assert_eq!(
            validate_object_name(""),
            Err((400, "InvalidObjectName".into()))
        );
        assert!(validate_object_name(&"a".repeat(1024)).is_ok());
        assert_eq!(
            validate_object_name(&"a".repeat(1025)),
            Err((400, "InvalidObjectName".into()))
        );
        assert_eq!(
            validate_object_name("a/./b"),
            Err((400, "InvalidObjectName".into()))
        );
        assert_eq!(
            validate_object_name("a/../b"),
            Err((400, "InvalidObjectName".into()))
        );
        assert!(validate_object_name("a/.hidden/b").is_ok());
    }

    #[test]
    fn ms06_golden_samples_match_error_xml() {
        // Samples pin the mocks3 error serializer; RustFS parity is checked
        // against recorded artifacts by tests/mocks3/test_recorded_fixtures.py.
        assert_eq!(
            error_xml(
                "NoSuchKey",
                &error_message("NoSuchKey", "kv/ns/a/b/k.kv"),
                Some("kv/ns/a/b/k.kv"),
                "REQUEST_ID"
            ),
            include_str!("../../../tests/mocks3/fixtures/sample_404.xml")
        );
        assert_eq!(
            error_xml(
                "InvalidObjectName",
                &error_message("InvalidObjectName", "/bad//key"),
                Some("/bad//key"),
                "REQUEST_ID"
            ),
            include_str!("../../../tests/mocks3/fixtures/sample_bad_name.xml")
        );
        assert_eq!(
            SAMPLE_404_BODY,
            include_str!("../../../tests/mocks3/fixtures/sample_404.xml")
        );
        assert_eq!(
            SAMPLE_BAD_NAME_BODY,
            include_str!("../../../tests/mocks3/fixtures/sample_bad_name.xml")
        );
    }

    #[test]
    fn error_xml_and_samples() {
        assert_eq!(error_code_for_status(404), "NoSuchKey");
        assert_eq!(error_code_for_status(403), "AccessDenied");
        assert_eq!(error_code_for_status(400), "InvalidRequest");
        assert_eq!(error_code_for_status(409), "Conflict");
        assert_eq!(error_code_for_status(500), "InternalError");
        assert_eq!(error_code_for_status(503), "SlowDown");
        assert_eq!(error_code_for_status(418), "Error");
        assert_eq!(
            error_message("NoSuchKey", "k"),
            "The specified key does not exist."
        );
        assert_eq!(
            error_message("InvalidObjectName", "k"),
            "The object name is invalid."
        );
        assert_eq!(error_message("AccessDenied", "k"), "Access Denied");
        assert_eq!(
            error_message("SlowDown", "k"),
            "Please reduce your request rate."
        );
        assert_eq!(error_message("InvalidRequest", "k"), "Invalid Request");
        assert_eq!(error_message("Weird", "k"), "Error: Weird");
        assert_eq!(
            error_xml(
                "NoSuchKey",
                "The specified key does not exist.",
                Some("kv/ns/a/b/k.kv"),
                "REQUEST_ID"
            ),
            SAMPLE_404_BODY
        );
        assert_eq!(
            error_xml(
                "InvalidObjectName",
                "The object name is invalid.",
                Some("/bad//key"),
                "REQUEST_ID"
            ),
            SAMPLE_BAD_NAME_BODY
        );
        assert!(error_xml("X", "m", None, "id-1").contains("<RequestId>id-1</RequestId>"));
        assert_eq!(format_last_modified(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(xml_escape("a&b<c>\"d\""), "a&amp;b&lt;c&gt;&quot;d&quot;");
    }

    #[test]
    fn xml_builders() {
        let x = list_xml(
            "b",
            &[("kv/a".into(), 3, "e".into())],
            Some("kv/a"),
            "kv/",
            1000,
        );
        assert!(x.contains("<Key>kv/a</Key><Size>3</Size><ETag>&quot;e&quot;</ETag>"));
        assert!(x.contains("<IsTruncated>true</IsTruncated>"));
        assert!(x.contains("<NextContinuationToken>kv/a</NextContinuationToken>"));
        let x = list_xml("b", &[], None, "", 10);
        assert!(x.contains("<IsTruncated>false</IsTruncated>"));
        assert!(!x.contains("NextContinuationToken"));
        let d = delete_result_xml(&["a".into()]);
        assert!(d.contains("<Deleted><Key>a</Key></Deleted>"));
        assert_eq!(
            strip_meta_prefix("X-Amz-Meta-Kv-Ns").as_deref(),
            Some("kv-ns")
        );
        assert_eq!(strip_meta_prefix("Content-Type"), None);
    }
}
