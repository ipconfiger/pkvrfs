//! Hot-reloadable secret files and AV-12 rotation/issuance helpers.

use sha2::{Digest, Sha256};

#[derive(Clone, Default)]
pub struct SecretFile {
    pub path: String,
    pub current: Option<String>,
    pub previous: Option<String>,
    pub generation: u32,
    last_sig: Option<(u64, u64, u64, u64, u32, u32, u32)>, // mtime, len, inode, mode, uid, gid
    pub last_error: Option<String>,
    pub fleet: bool,
}

impl std::fmt::Debug for SecretFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretFile")
            .field("path", &self.path)
            .field("current", &self.current.as_ref().map(|_| "<redacted>"))
            .field("previous", &self.previous.as_ref().map(|_| "<redacted>"))
            .field("generation", &self.generation)
            .field("last_error", &self.last_error)
            .field("fleet", &self.fleet)
            .finish_non_exhaustive()
    }
}

pub fn runtime_uid() -> u32 {
    #[cfg(unix)]
    {
        unsafe { libc::geteuid() as u32 }
    }
    #[cfg(not(unix))]
    {
        0
    }
}

/// Validate token file metadata: regular file, mode 0600, owner runtime uid.
#[cfg(unix)]
pub fn validate_file_metadata(path: &str) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::fs::PermissionsExt;
    let st = std::fs::metadata(path).map_err(|e| format!("token file {path}: {e}"))?;
    if !st.is_file() {
        return Err(format!("token file {path}: not a regular file"));
    }
    let mode = st.permissions().mode() & 0o777;
    if mode != 0o600 {
        return Err(format!(
            "token file {path}: permissions must be 0600 (got {mode:04o})"
        ));
    }
    let euid = runtime_uid();
    if st.uid() != euid {
        return Err(format!(
            "token file {path}: owner uid {} must be runtime user {euid}",
            st.uid()
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
pub fn validate_file_metadata(_path: &str) -> Result<(), String> {
    Ok(())
}

/// Parse and validate secret file contents: 1-2 non-empty lines, printable
/// non-whitespace ASCII, minimum length.
pub fn parse_contents(text: &str) -> Result<(String, Option<String>), String> {
    let lines: Vec<String> = text
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return Err("empty secret file".into());
    }
    if lines.len() > 2 {
        return Err("secret file has more than two lines".into());
    }
    for l in &lines {
        validate_secret_value(l)?;
    }
    Ok((lines[0].clone(), lines.get(1).cloned()))
}

pub fn validate_secret_value(l: &str) -> Result<(), String> {
    if l.len() < 16 {
        return Err("secret value is shorter than 16 characters".into());
    }
    if l.len() > 4096 {
        return Err("secret value is too long".into());
    }
    if !l.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("secret value contains non-printable or whitespace bytes".into());
    }
    Ok(())
}

pub fn validate_fleet_key_value(l: &str) -> Result<(), String> {
    validate_secret_value(l)?;
    if l.len() < 64 || !l.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("fleet key lines must be at least 64 hexadecimal characters".into());
    }
    Ok(())
}

pub fn parse_fleet_key_contents(text: &str) -> Result<(String, Option<String>), String> {
    let (cur, prev) = parse_contents(text)?;
    validate_fleet_key_value(&cur)?;
    if let Some(p) = &prev {
        validate_fleet_key_value(p)?;
    }
    Ok((cur, prev))
}

/// Read and validate a token file (metadata + contents).
pub fn read_validated(path: &str, fleet_key: bool) -> Result<(String, Option<String>), String> {
    validate_file_metadata(path)?;
    let text = std::fs::read_to_string(path).map_err(|e| format!("token file {path}: {e}"))?;
    if fleet_key {
        parse_fleet_key_contents(&text)
    } else {
        parse_contents(&text)
    }
}

/// Atomically replace a secret file: same-directory temp file, fsync, chmod
/// 0600, preserve owner when possible, then rename over the target.
pub fn atomic_write_secret(path: &str, text: &str) -> Result<(), String> {
    let (cur, prev) = parse_contents(text)?;
    let _ = (cur, prev);
    let dir = std::path::Path::new(path)
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = dir.join(format!(
        ".{}.tmp-{}-{nonce}",
        std::path::Path::new(path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("secret"),
        std::process::id()
    ));
    #[cfg(unix)]
    let opts = {
        use std::os::unix::fs::OpenOptionsExt;
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true).mode(0o600);
        o
    };
    #[cfg(not(unix))]
    let opts = {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        o
    };
    let mut f = opts
        .open(&tmp)
        .map_err(|e| format!("rotate {}: create temp: {e}", path))?;
    {
        use std::io::Write;
        f.write_all(text.as_bytes())
            .and_then(|_| f.sync_all())
            .map_err(|e| format!("rotate {}: write temp: {e}", path))?;
    }
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::fs::PermissionsExt;
        // Preserve the original owner when running privileged; otherwise the
        // runtime user owns the file. Always force mode 0600.
        if let Ok(orig) = std::fs::metadata(path) {
            unsafe {
                let _ = libc::fchown(f.as_raw_fd(), orig.uid(), orig.gid());
            }
        }
        f.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("rotate {}: chmod: {e}", path))?;
    }
    drop(f);
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("rotate {}: rename: {e}", path)
    })?;
    #[cfg(unix)]
    {
        if let Ok(df) = std::fs::File::open(&dir) {
            let _ = df.sync_all();
        }
    }
    Ok(())
}

/// AV-12 rotate-token begin: atomically write "new, old" (idempotent if the
/// file already has two lines).
pub fn rotate_begin(path: &str, fleet_key: bool) -> Result<(String, Option<String>), String> {
    let (cur, prev) = read_validated(path, fleet_key)?;
    if prev.is_some() {
        return Ok((cur, prev));
    }
    let mut seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
        ^ ((std::process::id() as u64) << 32);
    let mut new_tok = String::with_capacity(64);
    for _ in 0..8 {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        new_tok.push_str(&format!("{:08x}", (seed & 0xffff_ffff) as u32));
    }
    // Ensure the new value differs from the old one.
    if new_tok == cur {
        new_tok.push_str("00");
    }
    if fleet_key {
        validate_fleet_key_value(&new_tok)?;
    }
    let text = format!("{new_tok}\n{cur}\n");
    if fleet_key {
        parse_fleet_key_contents(&text)?;
    }
    atomic_write_secret(path, &text)?;
    Ok((new_tok, Some(cur)))
}

/// AV-12 rotate-token finish: collapse a two-line file to only the current
/// (first) line after verification has passed.
pub fn rotate_finish(path: &str, fleet_key: bool) -> Result<String, String> {
    let (cur, prev) = read_validated(path, fleet_key)?;
    if prev.is_some() {
        atomic_write_secret(path, &format!("{cur}\n"))?;
    }
    Ok(cur)
}

/// Generation id of a secret value (first 32 bits of its SHA-256, matching
/// SecretFile::generation / secret_generation{file}).
pub fn generation_of(value: &str) -> u32 {
    let mut h = Sha256::new();
    h.update(value.as_bytes());
    u32::from_be_bytes(h.finalize()[..4].try_into().unwrap())
}

/// AV-09 token issuance: b64url(HMAC-SHA256(fleet_key, "kvs3-inst-v1\0" || id)).
pub fn instance_token(key: &[u8], instance: &str) -> String {
    use base64::Engine as _;
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    type H = Hmac<Sha256>;
    let mut mac = H::new_from_slice(key).expect("hmac key");
    mac.update(b"kvs3-inst-v1\0");
    mac.update(instance.as_bytes());
    let tag = mac.finalize().into_bytes();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(tag)
}

impl SecretFile {
    pub fn new(path: &str) -> Self {
        Self {
            path: path.to_string(),
            current: None,
            previous: None,
            generation: 0,
            last_sig: None,
            last_error: None,
            fleet: false,
        }
    }

    pub fn new_fleet(path: &str) -> Self {
        let mut s = Self::new(path);
        s.fleet = true;
        s
    }

    fn signature(path: &str) -> Option<(u64, u64, u64, u64, u32, u32, u32)> {
        use std::os::unix::fs::MetadataExt;
        let md = std::fs::metadata(path).ok()?;
        Some((
            md.mtime() as u64,
            md.mtime_nsec() as u64,
            md.len(),
            md.ino(),
            md.mode() & 0o777,
            md.uid(),
            md.gid(),
        ))
    }

    /// Parse file contents (generic token file).
    pub fn parse_contents(text: &str) -> Result<(String, Option<String>), String> {
        parse_contents(text)
    }

    pub fn reload_if_changed(&mut self) -> Result<bool, String> {
        let sig = Self::signature(&self.path);
        if sig.is_some() && sig == self.last_sig && self.current.is_some() {
            return Ok(false);
        }
        let fleet = self.fleet;
        let text = match std::fs::read_to_string(&self.path) {
            Ok(t) => t,
            Err(e) => {
                let msg = e.to_string();
                self.last_error = Some(msg.clone());
                return Err(msg);
            }
        };
        if let Err(e) = validate_file_metadata(&self.path) {
            self.last_error = Some(e.clone());
            return Err(e);
        }
        let parsed = if fleet {
            parse_fleet_key_contents(&text)
        } else {
            parse_contents(&text)
        };
        let (cur, prev) = match parsed {
            Ok(v) => v,
            Err(e) => {
                self.last_error = Some(e.clone());
                self.last_sig = sig;
                return Err(e);
            }
        };
        let mut h = Sha256::new();
        h.update(cur.as_bytes());
        let gen = u32::from_be_bytes(h.finalize()[..4].try_into().unwrap());
        if self.current.as_deref() == Some(cur.as_str()) && self.previous == prev {
            self.last_sig = sig;
            return Ok(false);
        }
        self.current = Some(cur);
        self.previous = prev;
        self.generation = gen;
        self.last_sig = sig;
        self.last_error = None;
        Ok(true)
    }

    pub fn accepts(&self, token: &str) -> bool {
        let eq = |a: &str, b: &str| {
            a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
        };
        [self.current.as_deref(), self.previous.as_deref()]
            .into_iter()
            .flatten()
            .any(|t| eq(t, token))
    }
}

#[cfg(test)]
#[path = "tests/secret.rs"]
mod tests;
