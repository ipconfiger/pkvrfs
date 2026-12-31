use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotError {
    OutOfRange { slot: i32, rows: usize },
    TooLarge { len: usize, row_bytes: usize },
    NoRegion,
}

impl fmt::Display for SlotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SlotError::OutOfRange { slot, rows } => {
                write!(f, "slot {slot} out of range (rows={rows})")
            }
            SlotError::TooLarge { len, row_bytes } => {
                write!(f, "object body {len} exceeds row_bytes {row_bytes}")
            }
            SlotError::NoRegion => write!(f, "slot region not initialized"),
        }
    }
}

/// Raw view into the primary KV shared region. All unsafe pointer access in the
/// engine goes through this type.
#[derive(Debug, Clone)]
pub struct SlotRegion {
    base: *mut u8,
    rows: usize,
    row_bytes: usize,
}

// The region is pre-allocated by vLLM and each slot is owned by one operation at a time.
unsafe impl Send for SlotRegion {}
unsafe impl Sync for SlotRegion {}

impl SlotRegion {
    /// # Safety
    /// base must point to a writable region of at least rows * row_bytes bytes for
    /// the lifetime of this SlotRegion.
    pub unsafe fn new(base: *mut u8, rows: usize, row_bytes: usize) -> Self {
        Self {
            base,
            rows,
            row_bytes,
        }
    }

    pub fn rows(&self) -> usize {
        self.rows
    }
    pub fn row_bytes(&self) -> usize {
        self.row_bytes
    }

    fn check(&self, slot: i32) -> Result<usize, SlotError> {
        if slot < 0 || (slot as usize) >= self.rows {
            return Err(SlotError::OutOfRange {
                slot,
                rows: self.rows,
            });
        }
        Ok(slot as usize * self.row_bytes)
    }

    /// Write data into one slot. The write window is exactly [slot*row_bytes, +len).
    /// At most row_bytes bytes may be written; nothing is modified on error.
    pub fn write_slot(&self, slot: i32, data: &[u8]) -> Result<(), SlotError> {
        if data.len() > self.row_bytes {
            return Err(SlotError::TooLarge {
                len: data.len(),
                row_bytes: self.row_bytes,
            });
        }
        let off = self.check(slot)?;
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), self.base.add(off), data.len());
        }
        Ok(())
    }

    /// Copy one full row out of the region (used by PUT).
    pub fn read_slot(&self, slot: i32) -> Result<Vec<u8>, SlotError> {
        let off = self.check(slot)?;
        let slice = unsafe { std::slice::from_raw_parts(self.base.add(off), self.row_bytes) };
        Ok(slice.to_vec())
    }

    /// Borrow the full row slice. Caller must not hold it across mutation of the slot.
    pub fn slot_slice(&self, slot: i32) -> Result<&[u8], SlotError> {
        let off = self.check(slot)?;
        Ok(unsafe { std::slice::from_raw_parts(self.base.add(off), self.row_bytes) })
    }

    /// Raw address of a slot inside the shared region (used to describe the
    /// destination buffer to the RDMA transport).
    pub fn slot_addr(&self, slot: i32) -> Result<usize, SlotError> {
        let off = self.check(slot)?;
        Ok(self.base as usize + off)
    }

    /// # Safety
    /// The caller must own this slot exclusively for the duration of the returned
    /// mutable slice (submit_load -> JobResult / submit_put pin contract) and must
    /// not alias another borrow. Used by the zero-copy GET path to receive bytes
    /// directly into the vLLM primary-tier slot.
    #[allow(clippy::mut_from_ref)]
    pub unsafe fn slot_mut(&self, slot: i32) -> Result<&mut [u8], SlotError> {
        let off = self.check(slot)?;
        Ok(std::slice::from_raw_parts_mut(
            self.base.add(off),
            self.row_bytes,
        ))
    }
}

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Per-slot occupancy bitmap: a slot is set while a read job owns it
/// (loading or quarantined for RDMA). Prevents two live jobs writing the same
/// slot (DP-03: later job rows all LOCAL, slot_conflict += 1).
pub struct SlotGuard {
    st: Mutex<SlotState>,
}

struct SlotState {
    rows: usize,
    bits: Box<[AtomicU64]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotGuardError {
    OutOfRange,
    Duplicate,
    Conflict,
}

impl SlotGuard {
    pub fn new(rows: usize) -> Self {
        Self {
            st: Mutex::new(SlotState {
                rows,
                bits: words_for(rows),
            }),
        }
    }

    pub fn configure(&self, rows: usize) {
        let mut st = self.st.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        if st.rows != rows {
            st.rows = rows;
            st.bits = words_for(rows);
        }
    }

    pub fn rows(&self) -> usize {
        self.st
            .lock()
            .unwrap_or_else(|p| {
                kvs3_sync::lock::note_poison();
                p.into_inner()
            })
            .rows
    }

    /// Atomically claim all slots of a job. Returns the first conflict without
    /// leaving any slot claimed.
    pub fn acquire_all(&self, slots: &[i32]) -> Result<(), SlotGuardError> {
        let st = self.st.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        let rows = st.rows;
        let mut seen: Vec<usize> = Vec::with_capacity(slots.len());
        for &s in slots {
            if s < 0 || s as usize >= rows {
                return Err(SlotGuardError::OutOfRange);
            }
            let u = s as usize;
            if seen.contains(&u) {
                return Err(SlotGuardError::Duplicate);
            }
            seen.push(u);
        }
        for &u in &seen {
            let w = u / 64;
            let b = u % 64;
            if st.bits[w].load(Ordering::Relaxed) & (1u64 << b) != 0 {
                return Err(SlotGuardError::Conflict);
            }
        }
        for &u in &seen {
            let w = u / 64;
            let b = u % 64;
            st.bits[w].fetch_or(1u64 << b, Ordering::AcqRel);
        }
        Ok(())
    }

    pub fn release_all(&self, slots: &[i32]) {
        let st = self.st.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        let rows = st.rows;
        for &s in slots {
            if s < 0 || s as usize >= rows {
                continue;
            }
            let u = s as usize;
            let w = u / 64;
            let b = u % 64;
            st.bits[w].fetch_and(!(1u64 << b), Ordering::AcqRel);
        }
    }

    pub fn is_held(&self, slot: i32) -> bool {
        if slot < 0 {
            return false;
        }
        let st = self.st.lock().unwrap_or_else(|p| {
            kvs3_sync::lock::note_poison();
            p.into_inner()
        });
        let u = slot as usize;
        if u >= st.rows {
            return false;
        }
        st.bits[u / 64].load(Ordering::Acquire) & (1u64 << (u % 64)) != 0
    }
}

fn words_for(rows: usize) -> Box<[AtomicU64]> {
    let n = rows.div_ceil(64);
    (0..n.max(1))
        .map(|_| AtomicU64::new(0))
        .collect::<Vec<_>>()
        .into_boxed_slice()
}

pub const PREFAULT_BLOCK: usize = 2 << 20;

#[derive(Default)]
pub struct PrefaultStats {
    pub done: AtomicU64,
    pub failed: AtomicU64,
    pub total: AtomicU64,
    pub forced: AtomicU64,
    pub seconds_ms: AtomicU64,
}

impl SlotRegion {
    /// 2 MiB blocks covering the region (DP-12).
    pub fn blocks_2m(&self) -> usize {
        let len = self.rows.saturating_mul(self.row_bytes);
        len.div_ceil(PREFAULT_BLOCK)
    }

    fn block_ptr_len(&self, b: usize) -> (usize, usize) {
        let total = self.rows.saturating_mul(self.row_bytes);
        let off = b.saturating_mul(PREFAULT_BLOCK);
        let len = PREFAULT_BLOCK.min(total.saturating_sub(off));
        (self.base as usize + off, len)
    }

    /// True when every 4 KiB page in the 2 MiB block is resident (mincore).
    pub fn block_resident(&self, b: usize) -> bool {
        if b >= self.blocks_2m() {
            return false;
        }
        let (addr, len) = self.block_ptr_len(b);
        if len == 0 {
            return true;
        }
        let pages = len.div_ceil(4096);
        let mut vec = vec![0u8; pages];
        // SAFETY: addr/len describe a mapped region owned by vLLM and vec is
        // the mincore output array of pages bytes.
        let rc = unsafe { libc::mincore(addr as *mut libc::c_void, len, vec.as_mut_ptr()) };
        if rc != 0 {
            return false;
        }
        vec.iter().all(|v| v & 1 != 0)
    }

    /// Populate this process's page tables for an already-resident block.
    pub fn populate_write(&self, b: usize) -> Result<(), i32> {
        if b >= self.blocks_2m() {
            return Ok(());
        }
        let (addr, len) = self.block_ptr_len(b);
        if len == 0 {
            return Ok(());
        }
        const MADV_POPULATE_WRITE: libc::c_int = 23;
        // SAFETY: addr/len describe a mapped region; MADV_POPULATE_WRITE only
        // establishes page-table entries for resident pages.
        let rc = unsafe { libc::madvise(addr as *mut libc::c_void, len, MADV_POPULATE_WRITE) };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error().raw_os_error().unwrap_or(0))
        }
    }

    /// Prefault thread body: process 2 MiB blocks that vLLM has already
    /// touched. Blocks with no new residency for 60 s are forced.
    pub fn prefault(&self, stop: &AtomicBool, st: &PrefaultStats) {
        let start = std::time::Instant::now();
        let total = self.blocks_2m();
        st.total.store(total as u64, Ordering::Relaxed);
        let mut todo: Vec<usize> = (0..total).collect();
        let mut last_new = std::time::Instant::now();
        while !todo.is_empty() && !stop.load(Ordering::Relaxed) {
            let force = last_new.elapsed() >= std::time::Duration::from_secs(60);
            let before = todo.len();
            todo.retain(|&b| {
                if stop.load(Ordering::Relaxed) || !(force || self.block_resident(b)) {
                    return true;
                }
                if force {
                    st.forced.fetch_add(1, Ordering::Relaxed);
                }
                match self.populate_write(b) {
                    Ok(()) => {
                        st.done.fetch_add(1, Ordering::Relaxed);
                        false
                    }
                    Err(22) => {
                        // EINVAL: kernel < 5.14 lacks MADV_POPULATE_WRITE.
                        stop.store(true, Ordering::Relaxed);
                        true
                    }
                    Err(_) => {
                        st.failed.fetch_add(1, Ordering::Relaxed);
                        false
                    }
                }
            });
            if todo.len() < before {
                last_new = std::time::Instant::now();
            } else {
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
        st.seconds_ms
            .store(start.elapsed().as_millis() as u64, Ordering::Relaxed);
    }
}

/// Spawn the low-priority kvs3-prefault OS thread (nice 10).
pub fn spawn_prefault(
    r: Arc<SlotRegion>,
    stop: Arc<AtomicBool>,
    stats: Arc<PrefaultStats>,
) -> Result<std::thread::JoinHandle<()>, String> {
    std::thread::Builder::new()
        .name("kvs3-prefault".into())
        .spawn(move || {
            // Best-effort nice 10; ignore failure.
            unsafe {
                libc::setpriority(libc::PRIO_PROCESS, 0, 10);
            }
            r.prefault(&stop, &stats);
        })
        .map_err(|e| format!("spawn prefault thread: {e}"))
}

#[cfg(test)]
#[path = "tests/slots.rs"]
mod tests;
