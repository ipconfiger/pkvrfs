//! Control-plane TLS file watcher (SE-03). Actual TLS termination requires
//! rustls/axum-server; this module owns validation, hot-reload detection and
//! certificate generation tracking used by the server setup and metrics.

use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Default)]
pub struct TlsFiles {
    pub cert_path: String,
    pub key_path: String,
    pub generation: u32,
    pub cert_not_after_s: u64,
    cert_sig: Option<(u64, u64, u64, u64)>,
    key_sig: Option<(u64, u64, u64, u64)>,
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
        let cert =
            std::fs::read_to_string(cert_path).map_err(|e| format!("tls cert {cert_path}: {e}"))?;
        let key =
            std::fs::read_to_string(key_path).map_err(|e| format!("tls key {key_path}: {e}"))?;
        if !cert.contains("BEGIN CERTIFICATE") {
            return Err("tls cert is not PEM".into());
        }
        if !key.contains("PRIVATE KEY") {
            return Err("tls key is not PEM".into());
        }
        Ok(())
    }

    /// Reload if cert or key changed; invalid new material keeps old generation.
    pub fn reload_if_changed(&mut self) -> Result<bool, String> {
        let cs = sig(&self.cert_path);
        let ks = sig(&self.key_path);
        if cs.is_some() && cs == self.cert_sig && ks == self.key_sig && self.generation != 0 {
            return Ok(false);
        }
        Self::validate_pair(&self.cert_path, &self.key_path)?;
        let cert = std::fs::read_to_string(&self.cert_path).map_err(|e| e.to_string())?;
        let key = std::fs::read_to_string(&self.key_path).map_err(|e| e.to_string())?;
        let mut h = Sha256::new();
        h.update(cert.as_bytes());
        h.update(key.as_bytes());
        self.generation = u32::from_be_bytes(h.finalize()[..4].try_into().unwrap());
        self.cert_sig = cs;
        self.key_sig = ks;
        Ok(true)
    }
}

#[cfg(test)]
#[path = "tests/tls.rs"]
mod tests;
