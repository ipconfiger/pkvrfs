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

#[cfg(test)]
#[path = "tests/slots.rs"]
mod tests;
