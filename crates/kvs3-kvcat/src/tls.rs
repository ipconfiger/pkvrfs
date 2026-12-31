//! Control-plane TLS (SE-03): rustls listener, certificate validation,
//! expiry tracking and hot reload. Plaintext remains the default for
//! loopback/dev deployments; TLS is enabled only when tls_cert/tls_key are
//! configured, and then startup fails closed on invalid material.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio::sync::{RwLock, Semaphore};
use tokio_rustls::server::TlsStream;
use tokio_rustls::TlsAcceptor;

use rustls::pki_types::CertificateDer;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::ServerConfig;

#[derive(Clone)]
struct StaticCert(Arc<CertifiedKey>);

impl std::fmt::Debug for StaticCert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StaticCert")
    }
}

impl ResolvesServerCert for StaticCert {
    fn resolve(&self, _client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
}

pub fn current_epoch_s() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn parse_der_tlv(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let tag = *data.first()?;
    let (len, hdr) = if data.get(1)? & 0x80 == 0 {
        (*data.get(1)? as usize, 2usize)
    } else {
        let n = (*data.get(1)? & 0x7f) as usize;
        if n == 0 || n > 4 || data.len() < 2 + n {
            return None;
        }
        let mut len = 0usize;
        for i in 0..n {
            len = (len << 8) | (*data.get(2 + i)? as usize);
        }
        (len, 2 + n)
    };
    if data.len() < hdr + len {
        return None;
    }
    Some((tag, &data[hdr..hdr + len], &data[hdr + len..]))
}

fn parse_asn1_time(tag: u8, bytes: &[u8]) -> Option<u64> {
    let s = std::str::from_utf8(bytes).ok()?;
    let (year, rest) = match tag {
        0x17 => {
            if !s.ends_with('Z') || bytes.len() < 13 {
                return None;
            }
            let yy: u64 = s.get(0..2)?.parse().ok()?;
            let year = if yy >= 50 { 1900 + yy } else { 2000 + yy };
            (year, &s[2..])
        }
        0x18 => {
            if !s.ends_with('Z') || bytes.len() < 15 {
                return None;
            }
            let year: u64 = s.get(0..4)?.parse().ok()?;
            (year, &s[4..])
        }
        _ => return None,
    };
    let month: i64 = rest.get(0..2)?.parse().ok()?;
    let day: i64 = rest.get(2..4)?.parse().ok()?;
    let hour: i64 = rest.get(4..6)?.parse().ok()?;
    let min: i64 = rest.get(6..8)?.parse().ok()?;
    let sec: i64 = rest.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    // Days since civil epoch (Howard Hinnant algorithm).
    let y = year as i64 - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    let total = days * 86400 + hour * 3600 + min * 60 + sec;
    if total < 0 {
        return None;
    }
    Some(total as u64)
}

/// Extract notAfter (Unix seconds) from a DER X.509 certificate.
pub fn cert_not_after(cert_der: &[u8]) -> Option<u64> {
    let (tag, cert_body, _) = parse_der_tlv(cert_der)?;
    if tag != 0x30 {
        return None;
    }
    let (tbs_tag, tbs_body, _) = parse_der_tlv(cert_body)?;
    if tbs_tag != 0x30 {
        return None;
    }
    let mut rest = tbs_body;
    let mut seen_serial = false;
    let mut seen_sig = false;
    let mut seen_issuer = false;
    while !rest.is_empty() {
        let (tag, body, next) = parse_der_tlv(rest)?;
        rest = next;
        if tag == 0xa0 && !seen_serial {
            continue;
        }
        if !seen_serial {
            if tag != 0x02 {
                return None;
            }
            seen_serial = true;
            continue;
        }
        if !seen_sig {
            if tag != 0x30 {
                return None;
            }
            seen_sig = true;
            continue;
        }
        if !seen_issuer {
            seen_issuer = true;
            continue;
        }
        if tag == 0x30 {
            let (_t1, _b1, r2) = parse_der_tlv(body)?;
            let (t2, b2, _r3) = parse_der_tlv(r2)?;
            return parse_asn1_time(t2, b2);
        }
        return None;
    }
    None
}

/// Build a rustls ServerConfig, validating PEM parsing, cert/key pairing
/// (CertifiedKey::keys_match) and certificate expiry.
pub fn build_server_config(
    cert_path: &str,
    key_path: &str,
) -> Result<(Arc<ServerConfig>, u64), String> {
    let cert_text = std::fs::read(cert_path).map_err(|e| format!("tls cert {cert_path}: {e}"))?;
    let key_text = std::fs::read(key_path).map_err(|e| format!("tls key {key_path}: {e}"))?;
    let mut crd = std::io::Cursor::new(cert_text.as_slice());
    let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut crd)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("tls cert {cert_path}: {e}"))?;
    if certs.is_empty() {
        return Err(format!("tls cert {cert_path}: no CERTIFICATE block"));
    }
    let mut krd = std::io::Cursor::new(key_text.as_slice());
    let key = rustls_pemfile::private_key(&mut krd)
        .map_err(|e| format!("tls key {key_path}: {e}"))?
        .ok_or_else(|| format!("tls key {key_path}: no PRIVATE KEY block"))?;
    let not_after = cert_not_after(certs[0].as_ref())
        .ok_or_else(|| format!("tls cert {cert_path}: cannot parse notAfter"))?;
    if not_after <= current_epoch_s() {
        return Err(format!("tls cert {cert_path}: certificate is expired"));
    }
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let certified = CertifiedKey::from_der(certs.clone(), key.clone_key(), &provider)
        .map_err(|e| format!("tls cert/key pair invalid: {e}"))?;
    certified
        .keys_match()
        .map_err(|e| format!("tls cert/key mismatch: {e}"))?;
    let cfg = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("tls protocol config: {e}"))?
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(StaticCert(Arc::new(certified))));
    Ok((Arc::new(cfg), not_after))
}

#[derive(Clone, Default)]
pub struct TlsFiles {
    pub cert_path: String,
    pub key_path: String,
    pub generation: u32,
    pub cert_not_after_s: u64,
    cert_sig: Option<(u64, u64, u64, u64)>,
    key_sig: Option<(u64, u64, u64, u64)>,
    pub server_config: Option<Arc<ServerConfig>>,
    pub last_error: Option<String>,
}

fn sig(path: &str) -> Option<(u64, u64, u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).ok()?;
    Some((m.mtime() as u64, m.mtime_nsec() as u64, m.len(), m.ino()))
}

impl TlsFiles {
    pub fn new(cert_path: &str, key_path: &str) -> Self {
        Self {
            cert_path: cert_path.to_string(),
            key_path: key_path.to_string(),
            ..Self::default()
        }
    }

    pub fn validate_pair(cert_path: &str, key_path: &str) -> Result<(), String> {
        build_server_config(cert_path, key_path).map(|_| ())
    }

    /// Reload if cert or key changed; invalid new material keeps the previous
    /// good generation and server config.
    pub fn reload_if_changed(&mut self) -> Result<bool, String> {
        let cs = sig(&self.cert_path);
        let ks = sig(&self.key_path);
        if cs.is_some() && cs == self.cert_sig && ks == self.key_sig && self.generation != 0 {
            return Ok(false);
        }
        let (cfg, not_after) = match build_server_config(&self.cert_path, &self.key_path) {
            Ok(v) => v,
            Err(e) => {
                self.last_error = Some(e.clone());
                // Record the attempted signatures so a bad file does not spin
                // re-validation every second; any further change retries.
                self.cert_sig = cs;
                self.key_sig = ks;
                return Err(e);
            }
        };
        let cert = std::fs::read(&self.cert_path).map_err(|e| e.to_string())?;
        let key = std::fs::read(&self.key_path).map_err(|e| e.to_string())?;
        let mut h = Sha256::new();
        h.update(&cert);
        h.update(&key);
        let generation = u32::from_be_bytes(h.finalize()[..4].try_into().unwrap());
        self.generation = generation;
        self.cert_not_after_s = not_after;
        self.cert_sig = cs;
        self.key_sig = ks;
        self.server_config = Some(cfg);
        self.last_error = None;
        Ok(true)
    }
}

#[derive(Clone)]
pub struct TlsShared {
    pub config: Arc<RwLock<Arc<ServerConfig>>>,
    pub permits: Arc<Semaphore>,
    pub state: Arc<crate::state::KvcatState>,
}

impl TlsShared {
    pub fn new(
        config: Arc<ServerConfig>,
        state: Arc<crate::state::KvcatState>,
        permits: usize,
    ) -> Self {
        Self {
            config: Arc::new(RwLock::new(config)),
            permits: Arc::new(Semaphore::new(permits.max(1))),
            state,
        }
    }

    pub async fn swap(
        &self,
        config: Arc<ServerConfig>,
        not_after_s: u64,
        generation: u32,
        file: &str,
    ) {
        {
            let mut w = self.config.write().await;
            *w = config;
        }
        self.state
            .metrics
            .tls_cert_not_after_seconds
            .store(not_after_s, std::sync::atomic::Ordering::Relaxed);
        self.state
            .metrics
            .secret_generation
            .lock()
            .unwrap()
            .insert(file.to_string(), generation);
    }
}

/// axum Listener that performs bounded, permitted TLS handshakes.
pub struct TlsListener {
    listener: TcpListener,
    shared: TlsShared,
}

impl TlsListener {
    pub fn new(listener: TcpListener, shared: TlsShared) -> Self {
        Self { listener, shared }
    }
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<tokio::net::TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (stream, addr) = match self.listener.accept().await {
                Ok(v) => v,
                Err(e) => {
                    crate::logging::emit_auto(
                        "error",
                        format!("kvs3-kvcat warning: tcp accept failed: {e}"),
                    );
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    continue;
                }
            };
            let permit = match self.shared.permits.clone().try_acquire_owned() {
                Ok(p) => p,
                Err(_) => {
                    self.shared
                        .state
                        .metrics
                        .tls_handshake_failures_total
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    crate::logging::emit_auto(
                        "error",
                        format!("tls_handshake_rejected addr={addr} reason=busy"),
                    );
                    continue;
                }
            };
            let config = {
                let g = self.shared.config.read().await;
                g.clone()
            };
            let acceptor = TlsAcceptor::from(config);
            let hs = tokio::time::timeout(Duration::from_secs(10), acceptor.accept(stream)).await;
            drop(permit);
            match hs {
                Ok(Ok(tls)) => return (tls, addr),
                Ok(Err(e)) => {
                    self.shared
                        .state
                        .metrics
                        .tls_handshake_failures_total
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    crate::logging::emit_auto(
                        "error",
                        format!("tls_handshake_failed addr={addr} detail={e}"),
                    );
                }
                Err(_) => {
                    self.shared
                        .state
                        .metrics
                        .tls_handshake_failures_total
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    crate::logging::emit_auto(
                        "error",
                        format!("tls_handshake_failed addr={addr} detail=timeout"),
                    );
                }
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

#[cfg(test)]
#[path = "tests/tls.rs"]
mod tests;
