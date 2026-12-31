use std::ffi::CString;
use std::io;
use std::os::fd::RawFd;
use xxhash_rust::xxh3::Xxh3;

pub const BODY_COUNT: usize = 16;

/// Pre-generated object bodies stored in memfds. Each row size has 16 bodies
/// so the read path cycles across more than the last-level cache at 20 MiB.
pub struct BodyStore {
    row_bytes: usize,
    fds: Vec<RawFd>,
    xxh3: Vec<String>,
}

impl BodyStore {
    pub fn new(row_bytes: usize, count: usize) -> io::Result<Self> {
        if row_bytes == 0 || count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "row_bytes and count must be > 0",
            ));
        }
        let mut fds = Vec::with_capacity(count);
        let mut xxh3 = Vec::with_capacity(count);
        for idx in 0..count {
            let name = CString::new(format!("kvs3-bench-body-{idx}"))
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
            // SAFETY: name is a valid NUL-terminated string; flags only MFD_CLOEXEC.
            let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
            if fd < 0 {
                let e = io::Error::last_os_error();
                for f in &fds {
                    unsafe {
                        libc::close(*f);
                    }
                }
                return Err(e);
            }
            if let Err(e) = write_body(fd, row_bytes, idx).map(|h| {
                xxh3.push(h);
            }) {
                unsafe {
                    libc::close(fd);
                }
                for f in &fds {
                    unsafe {
                        libc::close(*f);
                    }
                }
                return Err(e);
            }
            fds.push(fd);
        }
        Ok(Self {
            row_bytes,
            fds,
            xxh3,
        })
    }

    pub fn row_bytes(&self) -> usize {
        self.row_bytes
    }

    pub fn count(&self) -> usize {
        self.fds.len()
    }

    pub fn body_index_for_hash0(&self, hash0: u8) -> usize {
        hash0 as usize % self.fds.len()
    }

    pub fn fd(&self, idx: usize) -> RawFd {
        self.fds[idx]
    }

    pub fn xxh3(&self, idx: usize) -> &str {
        &self.xxh3[idx]
    }

    pub fn xxh3_all(&self) -> Vec<String> {
        self.xxh3.clone()
    }
}

impl Drop for BodyStore {
    fn drop(&mut self) {
        for fd in &self.fds {
            unsafe {
                libc::close(*fd);
            }
        }
    }
}

fn write_body(fd: RawFd, row_bytes: usize, idx: usize) -> io::Result<String> {
    write_body_with(fd, row_bytes, idx, |fd, ptr, len, off| unsafe {
        libc::pwrite(fd, ptr as *const libc::c_void, len, off)
    })
}

fn body_byte(idx: usize, chunk_no: usize, j: usize) -> u8 {
    ((idx as u32).wrapping_mul(31)
        ^ (chunk_no as u32).wrapping_mul(131)
        ^ (j as u32).wrapping_mul(17)
        ^ ((j >> 8) as u32).wrapping_mul(7)) as u8
}

/// Write the deterministic body using an injected pwrite implementation
/// (tests force short writes). The offset always advances by exactly the
/// number of bytes written and the buffer pointer advances in lockstep.
fn write_body_with<F>(fd: RawFd, row_bytes: usize, idx: usize, mut pwrite: F) -> io::Result<String>
where
    F: FnMut(RawFd, *const u8, usize, libc::off_t) -> isize,
{
    let len = row_bytes as libc::off_t;
    // SAFETY: fd is a fresh memfd; ftruncate with a non-negative length.
    if unsafe { libc::ftruncate(fd, len) } != 0 {
        return Err(io::Error::last_os_error());
    }
    const CHUNK: usize = 64 * 1024;
    let mut buf = vec![0u8; CHUNK.min(row_bytes)];
    let mut hasher = Xxh3::new();
    let mut written = 0usize;
    let mut chunk_no = 0usize;
    while written < row_bytes {
        let n = (row_bytes - written).min(buf.len());
        for (j, b) in buf[..n].iter_mut().enumerate() {
            *b = body_byte(idx, chunk_no, j);
        }
        hasher.update(&buf[..n]);
        let mut done = 0usize;
        while done < n {
            let r = pwrite(
                fd,
                buf.as_ptr().wrapping_add(done),
                n - done,
                (written + done) as libc::off_t,
            );
            if r < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            if r == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "pwrite to memfd returned 0",
                ));
            }
            done += r as usize;
        }
        written += n;
        chunk_no += 1;
    }
    Ok(format!("{:016x}", hasher.digest()))
}

/// Parsed metadata for a kv/ object key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KvKeyInfo {
    pub ns: String,
    pub kid: String,
    pub hash: Vec<u8>,
}

/// Parse `kv/{ns}/{h0h1}/{h2h3}/{kid}.kv` and return ns/kid/hash bytes.
pub fn parse_kv_object_key(key: &str) -> Option<KvKeyInfo> {
    let rest = key.strip_prefix("kv/")?;
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() != 4 {
        return None;
    }
    let ns = parts[0];
    let h01 = parts[1];
    let h23 = parts[2];
    let kid = parts[3].strip_suffix(".kv")?;
    let (hash_hex, group) = kid.rsplit_once("-g")?;
    if hash_hex.len() < 8 || !group.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if h01.len() != 2 || h23.len() != 2 {
        return None;
    }
    let hash = hex::decode(hash_hex).ok()?;
    Some(KvKeyInfo {
        ns: ns.to_string(),
        kid: kid.to_string(),
        hash,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_object_key_and_derives_hash() {
        let hash_hex = format!("ab{}", "cd".repeat(31));
        let key = format!("kv/0123456789abcdef/ab/cd/{hash_hex}-g7.kv");
        let info = parse_kv_object_key(&key).unwrap();
        assert_eq!(info.ns, "0123456789abcdef");
        assert_eq!(info.kid, format!("{hash_hex}-g7"));
        assert_eq!(info.hash[0], 0xab);
        assert!(parse_kv_object_key("kv/_kvs3_probe/abc").is_none());
        assert!(parse_kv_object_key("kvcat-meta/x").is_none());
    }

    #[test]
    fn memfd_bodies_have_stable_xxh3() {
        let store = BodyStore::new(4096, 4).unwrap();
        assert_eq!(store.count(), 4);
        assert_eq!(store.row_bytes(), 4096);
        assert_eq!(store.body_index_for_hash0(0xab) & 0xff, 0xab % 4);
        // Re-generating in the same process yields identical hashes.
        let store2 = BodyStore::new(4096, 4).unwrap();
        assert_eq!(store.xxh3_all(), store2.xxh3_all());
        for h in store.xxh3_all() {
            assert_eq!(h.len(), 16);
        }
    }

    #[test]
    fn short_pwrite_advances_offset_and_buffer_without_gaps() {
        let row_bytes = 4096usize;
        let idx = 3usize;
        let path =
            std::env::temp_dir().join(format!("kvs3-bench-short-write-{}.bin", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let fd = std::os::fd::AsRawFd::as_raw_fd(&file);
        // Force at most 7 bytes per pwrite to exercise partial writes.
        let hash = write_body_with(fd, row_bytes, idx, |fd, ptr, len, off| unsafe {
            libc::pwrite(fd, ptr as *const libc::c_void, len.min(7), off)
        })
        .unwrap();
        let mut actual = vec![0u8; row_bytes];
        std::io::Read::read_exact(&mut std::fs::File::open(&path).unwrap(), &mut actual).unwrap();
        let expected: Vec<u8> = (0..row_bytes)
            .map(|j| body_byte(idx, j / (64 * 1024), j % (64 * 1024)))
            .collect();
        assert_eq!(actual, expected);
        assert_eq!(
            hash,
            format!("{:016x}", xxhash_rust::xxh3::xxh3_64(&expected))
        );
        let _ = std::fs::remove_file(&path);
    }
}
