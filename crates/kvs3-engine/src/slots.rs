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
mod tests {
    use super::*;

    fn region(buf: &mut [u8], rows: usize, row_bytes: usize) -> SlotRegion {
        unsafe { SlotRegion::new(buf.as_mut_ptr(), rows, row_bytes) }
    }

    #[test]
    fn single_round_zeroes_only_target_slot() {
        let mut buf = vec![0u8; 3 * 8];
        let r = region(&mut buf, 3, 8);
        assert_eq!(r.rows(), 3);
        assert_eq!(r.row_bytes(), 8);
        r.write_slot(1, &[1, 2, 3, 4]).unwrap();
        assert_eq!(&buf[0..8], &[0u8; 8]);
        assert_eq!(&buf[8..16], &[1, 2, 3, 4, 0, 0, 0, 0]);
        assert_eq!(&buf[16..24], &[0u8; 8]);
        // Second round overwrites only target slot with a different pattern.
        r.write_slot(0, &[9u8; 8]).unwrap();
        assert_eq!(&buf[0..8], &[9u8; 8]);
        assert_eq!(&buf[8..16], &[1, 2, 3, 4, 0, 0, 0, 0]);
        assert_eq!(r.read_slot(0).unwrap(), vec![9u8; 8]);
        assert_eq!(r.slot_slice(1).unwrap(), &[1, 2, 3, 4, 0, 0, 0, 0]);
    }

    #[test]
    fn boundary_checks_never_write() {
        let mut buf = vec![0u8; 16];
        let r = region(&mut buf, 2, 8);
        assert_eq!(
            r.write_slot(-1, b"x"),
            Err(SlotError::OutOfRange { slot: -1, rows: 2 })
        );
        assert_eq!(
            r.write_slot(2, b"x"),
            Err(SlotError::OutOfRange { slot: 2, rows: 2 })
        );
        assert_eq!(
            r.write_slot(0, &[1u8; 9]),
            Err(SlotError::TooLarge {
                len: 9,
                row_bytes: 8
            })
        );
        assert_eq!(
            r.read_slot(-1),
            Err(SlotError::OutOfRange { slot: -1, rows: 2 })
        );
        assert_eq!(
            r.read_slot(2),
            Err(SlotError::OutOfRange { slot: 2, rows: 2 })
        );
        assert_eq!(
            r.slot_slice(5),
            Err(SlotError::OutOfRange { slot: 5, rows: 2 })
        );
        assert!(buf.iter().all(|b| *b == 0));
        // Error Display branches.
        assert!(SlotError::NoRegion.to_string().contains("not initialized"));
        assert!(SlotError::OutOfRange { slot: 1, rows: 1 }
            .to_string()
            .contains("out of range"));
        assert!(SlotError::TooLarge {
            len: 2,
            row_bytes: 1
        }
        .to_string()
        .contains("exceeds"));
    }
}
