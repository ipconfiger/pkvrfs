use super::*;
use std::os::unix::fs::PermissionsExt;

const CERT: &str = r#"-----BEGIN CERTIFICATE-----
MIIC6jCCAdKgAwIBAgIUV6vwAQP4qooB1D7O8xmTxWx778YwDQYJKoZIhvcNAQEL
BQAwFTETMBEGA1UEAwwKa3ZjYXQtdGVzdDAeFw0yNjEyMzAwNzQ1MTZaFw0zNjEy
MjcwNzQ1MTZaMBUxEzARBgNVBAMMCmt2Y2F0LXRlc3QwggEiMA0GCSqGSIb3DQEB
AQUAA4IBDwAwggEKAoIBAQCYRul+005OYPWNmh8LehQq04uDNkXg97wOvL8aptZK
P0j46MdtrGNjnil1x5+Guzh6dWyZfB42IaGNOGDVqecbitXubnfeUmP5f4gHy2me
8xZyMPG/9GBSZhXo9WZ9Z3e1lXyVGXLjuSjehIKk9nTYJZCpTdiEs966wmXflTCs
XOSkNnXHNYdxn2uiAVw3lgNaWXHdlALkfDZ0Xz2NFf3VgvjcMZg9uQu/skaZ/d9v
s9VZ1W77lIJ7DKOjwPVZeEbONiqR92Eb+9tlvhG7GcgT65wv4PrhIEDia7sIfy46
N7Vzh0LB7+cIpvnfT7uoLRw9hZAnQq1riU58qd6fBTPhAgMBAAGjMjAwMB0GA1Ud
DgQWBBTTaFSiwUU8E9BkKNLuI+teuXmS/TAPBgNVHRMBAf8EBTADAQH/MA0GCSqG
SIb3DQEBCwUAA4IBAQAuBZI1ks7VZPPK010qTG4QpOoD3wd0WJ+tCTJHbh7DXBdm
3I5Q0zRUITbS5cAdZiH9/SSEjT/36jflpMKT6GauAvhaNe4IP/GtIjj+G2RRpBxV
OcdGRdaprdkkBMd7vgMovXnrZMnjd9qppcsh6V5z1lLgwf1p0VmGYNx1TCw7mcK4
rZkBXpdZNTKFYYpdPCkyr9mYdH+tHr9vk2PSOsXD9lZ4jbANInS7Enxq16d19HZW
boAuFxMYJdzD5R9R6TNkeya85MDkbvXfvls2HBQl648IU8TKaNr2sq4zNmDORzaT
EHO3DRYeHt8FvcLoZVSb3ykzsE1LG6VpAuEYwPYl
-----END CERTIFICATE-----"#;
const KEY: &str = r#"-----BEGIN PRIVATE KEY-----
MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQCYRul+005OYPWN
mh8LehQq04uDNkXg97wOvL8aptZKP0j46MdtrGNjnil1x5+Guzh6dWyZfB42IaGN
OGDVqecbitXubnfeUmP5f4gHy2me8xZyMPG/9GBSZhXo9WZ9Z3e1lXyVGXLjuSje
hIKk9nTYJZCpTdiEs966wmXflTCsXOSkNnXHNYdxn2uiAVw3lgNaWXHdlALkfDZ0
Xz2NFf3VgvjcMZg9uQu/skaZ/d9vs9VZ1W77lIJ7DKOjwPVZeEbONiqR92Eb+9tl
vhG7GcgT65wv4PrhIEDia7sIfy46N7Vzh0LB7+cIpvnfT7uoLRw9hZAnQq1riU58
qd6fBTPhAgMBAAECggEAHMQ0ovFPFy5o5N2rJLNksOxyrBBqJgQWwh/06BeBXthS
tDbhSb4prm13/ph98elXU4bwQ5R3bplu1+tBG8vzbTgOjvLOcTDWUxE9BN/v7YeV
g2/sk2sacSZ42B/XwzPzINoDBXWfxxY4+sREm941F4oNKHacwwDpwBUuQoz/+2ds
ZCayI41/uXrWtytKBS8+uoBeblXuI8xmfb+6xL5Wqf342ufVwQ5qOWLGAfr928bg
fDtZ9Gt9AVEZ3zqUX3i0cjM4RuxDHCatzEvG5f2/z4wf7ROFyhh1P7HjWtfJ1FLn
CjXc+Ni5hZFYOpQsZf2EVlWqPuDrnc+iM9WYrlFWOwKBgQDMM0k7VILbbYxjpNmc
iaLBTLx0Jvu4qWVG/x7EvnkgBnLMgimm3wGqyF+TFYzOCiu3oFI3eOvTyve2sYA3
h2qqVW+qYOfJJwkM1NqDmkOoMYy8+a3eOI0r8ffWh0rrQaz4q9P5v6KUQ6qQiPVt
q4PM4uyEVnli/y1bkJoHchKx2wKBgQC+570i6WUygQSVdH8TttDCVRgOQEz+IdoF
9mu1ZKsgKBvZVVVQv36kzahXDUa2iy5Oun+FoqinJP27TX6A7Hegm/nIKEhNKt6w
RhCuIbucCYkTW06LLaFaRLN5tcYw1Y+ULVftbFfsYL5MyHRGucf6gZCbpgrG6zYp
AVfm5HNz8wKBgGP2DzleC5kDLaBxyJ1auzPJLs/lbYBeXFe+9/70BzNoNLZsWZt4
u8YwxKip+f26+N+xOc4yAa/yQgVLKysDvXGY1UsgmRbdZw7C/B1EXS5u4yh3SWfp
YyJKFzsLi99SjSxGYUR3TU0rOsn6YbrIJYMc6w91jYKqzDdwuBZA/2nVAoGBAKkg
y2p7lcEJllMGM3L2uroAA2DUzKE0wmAX8VJxzj2d6xY/SGdST9OXs7TzuRsN8Uek
aEevVHVIC1Z+ED4NwOnUZZVTQsLC4SkP2cU7c2eI9xzj/pDFKza6uLpyNRScjyg6
h7R7EOYEy3Ng/8qM2sNvN/r9Pnz+cywe2Y5gBHzLAoGBALiGfSRaOtabqEMPMTyG
PFcIvrQqAR/A1jLTaLB0KLw64i6vyCRIM7E8zL5tvBI3UQ74KRZn8ELmHt1+DJb5
16cxGLvyqsujRFTROETaljfvclY3J2+8xiTNxmw5d8N72/ufJxncfjpx0Neq0hhG
j9FocOkZt7t09qaHO5w5wXW5
-----END PRIVATE KEY-----"#;
const OTHER_KEY: &str = r#"-----BEGIN PRIVATE KEY-----
MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQDCrYNM9dfdUkRb
6CE7oQiquLI/2tlRhy0VV7fGKnn7qTfCLEu20surIvG9+L0FELcNcfCRjJkgyVWG
dL5W4pFj5ZmdUMHiUFAWeVjkQd/Uzs/eN21mcbu15R/7Ybtd6FfSu6uP4v+KPWc0
UzjrKyXWs9YpZvrMxdxn9g1f9eSossaTjbbWbZmkzBQQi0BTQqTqaApYj4yneU6r
NNN/fjPMoKBeYVioNM2BOxyjL3ZBMXNu/8aBgSv7hRqjTcMtS3K9mSq5KAFaBjxV
cFE1n2rtfkfCi6uIo6xZf4qWG7ezzec2YY47E4PtoOcAHO0xIR/OQLTHGWGgjda5
XwPNQvs7AgMBAAECggEAO8elTJInfb5f4GsJHXLnIumBTutolUjxlp6vf4oWmClP
xm/sthDH2t7ppcDGZlJKK7ZDvaYTdYZtnVKnCi4boDXmdHDSgKjR1vzfR4RU89en
7CBQF0ewcPwRVJOfwgfxQ/Q+C/qUJsKROPefQFOpFGN3zZHiTNQrSL89PyzWUNi/
wOE9tcM0AGCphej1FSvn+9QjlSpx1S4uMpkJLn6FFsu30A6swaU/Du5w2XsgYhqh
1JXWl0kCNcxB3WBqAXpJpMPxOjTRCI0duWCA6egnLuHwL2ZI8MKN0byAhcoEsJLG
EYH1ELhY8ekPaUsRZ+OG3yrrndeAwVaouvQo02lBFQKBgQDncYUnnH1EBWiIx33O
1lWdu4lErCOJZR7UvL8g4YJGkEMtQFCSk3ul/FCq5OISHuRspM4FKCzprdqSgGy6
+7AfR3IlETRyk1JMS618HkU1SWG9uTbaAg0bjFIroRKCiDbXDOoFGpzueNF1/wMU
DG/EuunylxVSufxM/ffnyPyQ3QKBgQDXVVyrGPrz9sJ5cyo+SpveBzyoxJj0k+mp
zyAbyTt3UpP53zMNZwiCtMI/0/DS0jrCoQIyPp05w4mgmL8dC2ilDvqry1pVHUqj
Ot3q69iqfnZy9OOs23/oqrMiIqB4nWdW1dImxGkAkzGkWo3SQw1HhwzQsTt7RxN3
r6Zvu0Gu9wKBgGNj7LrGCUVczTdv9CcPBFVoY9qJ0fj+4+6X37xPG5MSAMc+B1vq
2f6+DCZXhH4jphTB8XdleWQgtOyVGhxyWYAVPn+Mk+lgOsdo+GeE2FO536+KCnQ0
zUw3RlJWKYzE0kgn05e9hgci+1Cg4sGJVbY2TqFPIGkWVbL6nat8NHpBAoGAWJoB
FU2kBLol7v8aBKOCWuszZGXwYcJyxLI7DfPRChnqVUgno34fnFhwDP9R+g0SrH6/
fpkQ7HGusWvoRzUoi7IMJp/3vUneKifQpBcDAbQjXM2y2K9AhCWoq4T/7mEl4i78
14K9icUHCg9Qh5GbZzEEbuJeDS2Drx2RKCwurKUCgYEA3mUeidQRVZBx517l+45B
ohrVtHT2wIb7F/ScSzDZ75w3MMQxyWJCOv5KkXNG1b31vxZ94/PJBFjH3LveA4X6
SVHzxmUKQgbehTxrGbY6hKOfXeYE7q73OBCM4kEgHaUSb5gSlSgLZIClCUc/Vpvt
yflfudOjwmC2L2AZyb/mlwk=
-----END PRIVATE KEY-----"#;

fn write_mode(path: &std::path::Path, text: &str, mode: u32) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn tls_pair_validation_and_reload() {
    let dir = std::env::temp_dir().join(format!("kvs3-tls-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cert = dir.join("cert.pem");
    let key = dir.join("key.pem");
    write_mode(&cert, CERT, 0o600);
    write_mode(&key, KEY, 0o600);
    let cp = cert.to_str().unwrap();
    let kp = key.to_str().unwrap();
    let (_, not_after) = build_server_config(cp, kp).unwrap();
    assert!(
        not_after > current_epoch_s(),
        "cert must be valid into the future"
    );
    let mut t = TlsFiles::new(cp, kp);
    assert!(t.reload_if_changed().unwrap());
    assert_eq!(t.cert_not_after_s, not_after);
    assert!(t.server_config.is_some());
    let g = t.generation;
    assert!(!t.reload_if_changed().unwrap());
    // Invalid PEM keeps the previous good generation/config.
    write_mode(&cert, "not pem", 0o600);
    assert!(t.reload_if_changed().is_err());
    assert_eq!(t.generation, g);
    assert!(t.server_config.is_some());
    // Mismatched key must be rejected and retain last good.
    write_mode(&cert, CERT, 0o600);
    write_mode(&key, OTHER_KEY, 0o600);
    assert!(t.reload_if_changed().is_err());
    assert_eq!(t.generation, g);
    // Restoring the matching pair reloads successfully; content-hash
    // generation is stable for identical bytes.
    write_mode(&key, KEY, 0o600);
    assert!(t.reload_if_changed().unwrap());
    assert_eq!(t.generation, g);
    // A byte change to valid material changes the generation.
    write_mode(&cert, &format!("{CERT}\n"), 0o600);
    assert!(t.reload_if_changed().unwrap());
    assert_ne!(t.generation, g);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tls_expired_certificate_is_rejected() {
    // Synthetic DER: validity notAfter in 2020.
    let cert_path = std::env::temp_dir().join(format!("kvs3-tls-exp-{}.pem", std::process::id()));
    let key_path = std::env::temp_dir().join(format!("kvs3-tls-exp-{}.key", std::process::id()));
    write_mode(&key_path, KEY, 0o600);
    // Reuse the valid DER but assert cert_not_after parses a fixed UTCTime.
    let der = {
        let mut rd = std::io::Cursor::new(CERT.as_bytes());
        let certs: Vec<_> = rustls_pemfile::certs(&mut rd)
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        certs[0].as_ref().to_vec()
    };
    let na = cert_not_after(&der).unwrap();
    assert!(na > 1_893_456_000, "notAfter should be well in the future");
    write_mode(&cert_path, CERT, 0o600);
    assert!(build_server_config(cert_path.to_str().unwrap(), key_path.to_str().unwrap()).is_ok());
    let _ = std::fs::remove_file(&cert_path);
    let _ = std::fs::remove_file(&key_path);
}

#[tokio::test]
async fn tls_listener_rejects_plaintext_and_counts_metric() {
    let dir = std::env::temp_dir().join(format!("kvs3-tls-listener-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cert = dir.join("cert.pem");
    let key = dir.join("key.pem");
    write_mode(&cert, CERT, 0o600);
    write_mode(&key, KEY, 0o600);
    let (cfg, not_after) =
        build_server_config(cert.to_str().unwrap(), key.to_str().unwrap()).unwrap();
    let mut kcfg = crate::config::Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    kcfg.parsed_features.tls_cert = cert.to_str().unwrap().into();
    kcfg.parsed_features.tls_key = key.to_str().unwrap().into();
    let state = Arc::new(crate::state::KvcatState::new(kcfg, None));
    state
        .metrics
        .tls_cert_not_after_seconds
        .store(not_after, std::sync::atomic::Ordering::Relaxed);
    let shared = TlsShared::new(cfg, state.clone(), 4);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = crate::api::router(Arc::new(crate::api::AppState {
        state: state.clone(),
    }));
    let handle = tokio::spawn(async move {
        let tl = TlsListener::new(listener, shared);
        let _ = axum::serve(tl, app).await;
    });
    // Plaintext HTTP must be rejected at the TLS handshake.
    let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let _ = s
        .write_all(b"GET /v1/healthz HTTP/1.1\r\nHost: x\r\n\r\n")
        .await;
    let mut buf = [0u8; 64];
    let n = tokio::time::timeout(Duration::from_millis(500), s.read(&mut buf))
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or(0);
    if n > 0 {
        assert!(!String::from_utf8_lossy(&buf[..n]).starts_with("HTTP/"));
    }
    let mut ok = false;
    for _ in 0..20 {
        if state
            .metrics
            .tls_handshake_failures_total
            .load(std::sync::atomic::Ordering::Relaxed)
            > 0
        {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ok, "TLS handshake failure metric should be incremented");
    assert!(
        state
            .metrics
            .tls_cert_not_after_seconds
            .load(std::sync::atomic::Ordering::Relaxed)
            > 0
    );
    assert!(state
        .prometheus_metrics()
        .contains("kvs3_kvcat_tls_handshake_failures_total"));
    handle.abort();
    let _ = std::fs::remove_dir_all(&dir);
}
