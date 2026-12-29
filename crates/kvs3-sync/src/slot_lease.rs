use crate::shim::{atomic, UnsafeCell};

/// Each writer exclusively owns one cell of `rows`; the last writer to finish
/// receives ownership of the whole row set. This is the minimal form of the
/// invariant tracked by DP-03 I2.
pub struct SlotLease<T> {
    rows: Box<[UnsafeCell<T>]>,
    writers: atomic::AtomicUsize,
}

// SAFETY: during the write phase each cell has exactly one writer; finish()
// hands all writes to the unique consumer with AcqRel, after which no writer
// touches the rows again (the consumer becomes the sole owner).
unsafe impl<T: Send> Sync for SlotLease<T> {}
unsafe impl<T: Send> Send for SlotLease<T> {}

impl<T> SlotLease<T> {
    /// Create a lease over `rows`; every row gets one writer slot, so the
    /// initial writer count equals the number of rows.
    pub fn new(rows: Vec<T>) -> Self {
        let writers = atomic::AtomicUsize::new(rows.len());
        Self {
            rows: rows.into_iter().map(UnsafeCell::new).collect(),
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

    /// Write one row. During the write phase the caller must be the sole writer
    /// for `idx` (each writer owns one row).
    ///
    /// # Panics
    /// Panics if `idx` is out of bounds.
    pub fn write_row(&self, idx: usize, value: T) {
        self.rows[idx].with_mut(|ptr| unsafe {
            *ptr = value;
        });
    }

    /// Read one row. Only valid after ownership has been handed to the
    /// consumer (or for the writer's own row before `finish`).
    ///
    /// # Panics
    /// Panics if `idx` is out of bounds.
    pub fn with_row<R>(&self, idx: usize, f: impl FnOnce(&T) -> R) -> R {
        self.rows[idx].with(|ptr| f(unsafe { &*ptr }))
    }

    /// Mutate one row; same ownership requirements as `with_row`.
    ///
    /// # Panics
    /// Panics if `idx` is out of bounds.
    pub fn with_row_mut<R>(&self, idx: usize, f: impl FnOnce(&mut T) -> R) -> R {
        self.rows[idx].with_mut(|ptr| f(unsafe { &mut *ptr }))
    }

    /// Mark the calling writer done; returns true for the last writer, which
    /// now owns every row. Earlier writes are visible to that consumer.
    pub fn finish(&self) -> bool {
        #[cfg(not(planted_early_release))]
        let order = atomic::Ordering::AcqRel;
        #[cfg(planted_early_release)]
        let order = atomic::Ordering::Relaxed; // planted defect: release does not publish the writes
        self.writers.fetch_sub(1, order) == 1
    }
}
