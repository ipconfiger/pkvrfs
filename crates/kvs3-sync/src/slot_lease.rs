use crate::shim::{atomic, UnsafeCell};

const ROW_FREE: usize = 0;
const ROW_CLAIMED: usize = 1;
const ROW_DONE: usize = 2;

/// Each writer exclusively owns one cell of `rows`; the last writer to finish
/// receives ownership of the whole row set. This is the minimal form of the
/// invariant tracked by DP-03 I2.
///
/// The safe API encodes per-row ownership: `claim(idx)` atomically grants at
/// most one `RowSlot` per cell, and only the unique last `RowSlot::finish`
/// call yields a `FinishedLease` that exposes the completed rows. There is no
/// safe `&self` mutation/aliasing path over `UnsafeCell` (C078).
pub struct SlotLease<T> {
    rows: Box<[UnsafeCell<T>]>,
    claimed: Box<[atomic::AtomicUsize]>,
    writers: atomic::AtomicUsize,
}

// SAFETY: each cell is only reachable through a unique RowSlot claim (CAS
// ROW_FREE -> ROW_CLAIMED) or through the unique FinishedLease created when
// writers reaches zero with AcqRel release/acquire ordering. Distinct row
// slots access distinct cells, so T: Send is sufficient for sharing.
unsafe impl<T: Send> Sync for SlotLease<T> {}
unsafe impl<T: Send> Send for SlotLease<T> {}

/// Exclusive write ownership of one row cell.
pub struct RowSlot<'a, T> {
    lease: &'a SlotLease<T>,
    idx: usize,
}

impl<T> SlotLease<T> {
    /// Create a lease over `rows`; every row gets one writer slot, so the
    /// initial writer count equals the number of rows.
    pub fn new(rows: Vec<T>) -> Self {
        let writers = atomic::AtomicUsize::new(rows.len());
        let claimed = (0..rows.len())
            .map(|_| atomic::AtomicUsize::new(ROW_FREE))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            rows: rows.into_iter().map(UnsafeCell::new).collect(),
            claimed,
            writers,
        }
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Number of writers that have not yet called `finish`.
    pub fn writers(&self) -> usize {
        self.writers.load(atomic::Ordering::Relaxed)
    }

    /// Claim exclusive write ownership of row `idx`. Returns None if the row
    /// is out of bounds, already claimed, or already finished.
    pub fn claim(&self, idx: usize) -> Option<RowSlot<'_, T>> {
        let state = self.claimed.get(idx)?;
        state
            .compare_exchange(
                ROW_FREE,
                ROW_CLAIMED,
                atomic::Ordering::AcqRel,
                atomic::Ordering::Acquire,
            )
            .ok()?;
        Some(RowSlot { lease: self, idx })
    }
}

impl<'a, T> RowSlot<'a, T> {
    /// Write a complete value into this row (exclusive ownership).
    pub fn write(&mut self, value: T) {
        self.lease.rows[self.idx].with_mut(|ptr| unsafe {
            *ptr = value;
        });
    }

    /// Mutate this row (exclusive ownership).
    pub fn with_mut<R>(&mut self, f: impl FnOnce(&mut T) -> R) -> R {
        self.lease.rows[self.idx].with_mut(|ptr| f(unsafe { &mut *ptr }))
    }

    /// Mark this writer done; the last writer receives ownership of the whole
    /// row set. Earlier writes are visible to that consumer through the
    /// AcqRel release/acquire handoff.
    pub fn finish(self) -> Option<FinishedLease<'a, T>> {
        let state = &self.lease.claimed[self.idx];
        state.store(ROW_DONE, atomic::Ordering::Release);
        #[cfg(not(planted_early_release))]
        let order = atomic::Ordering::AcqRel;
        #[cfg(planted_early_release)]
        let order = atomic::Ordering::Relaxed; // planted defect: release does not publish the writes
        if self.lease.writers.fetch_sub(1, order) == 1 {
            Some(FinishedLease { lease: self.lease })
        } else {
            None
        }
    }
}

/// Unique ownership of a finished row set.
pub struct FinishedLease<'a, T> {
    lease: &'a SlotLease<T>,
}

impl<T> FinishedLease<'_, T> {
    pub fn len(&self) -> usize {
        self.lease.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lease.is_empty()
    }

    /// Read a completed row.
    pub fn with_row<R>(&self, idx: usize, f: impl FnOnce(&T) -> R) -> R {
        self.lease.rows[idx].with(|ptr| f(unsafe { &*ptr }))
    }

    /// Mutate a completed row. Requires `&mut self`, so nested mutable/read
    /// aliasing cannot be expressed by safe code.
    pub fn with_row_mut<R>(&mut self, idx: usize, f: impl FnOnce(&mut T) -> R) -> R {
        self.lease.rows[idx].with_mut(|ptr| f(unsafe { &mut *ptr }))
    }
}
