//! Hot-reloadable secret files (AV-12).

use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Default)]
pub struct SecretFile {
    pub path: String,
    pub current: Option<String>,
    pub previous: Option<String>,
    pub generation: u32,
    last_sig: Option<(u64, u64, u64, u64)>, // mtime_ns, len, inode, dev
}

impl SecretFile {
    pub fn new(path: &str) -> Self {
        Self {
            path: path.to_string(),
            current: None,
            previous: None,
            generation: 0,
            last_sig: None,
        }
    }

    fn signature(path: &str) -> Option<(u64, u64, u64, u64)> {
        use std::os::unix::fs::MetadataExt;
        let md = std::fs::metadata(path).ok()?;
        Some((
            md.mtime() as u64,
            md.mtime_nsec() as u64,
            md.len(),
            md.ino(),
        ))
    }

    /// Parse file contents: 1-2 non-empty lines (current, previous).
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
        Ok((lines[0].clone(), lines.get(1).cloned()))
    }

    /// Reload if the file signature changed. Invalid contents keep the old
    /// values and return an error (AV-12).
    pub fn reload_if_changed(&mut self) -> Result<bool, String> {
        let sig = Self::signature(&self.path);
        if sig.is_some() && sig == self.last_sig {
            return Ok(false);
        }
        let text = std::fs::read_to_string(&self.path).map_err(|e| e.to_string())?;
        let (cur, prev) = Self::parse_contents(&text)?;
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
