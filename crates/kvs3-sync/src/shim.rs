//! Production uses `std`; model checking swaps in `loom` primitives.
//!
//! Business code should only import concurrency types from this module so the
//! same source compiles both normally and under `RUSTFLAGS="--cfg loom"`.

#[cfg(loom)]
pub use loom::{
    cell::UnsafeCell,
    sync::{atomic, Arc, Mutex, RwLock},
    thread,
};
#[cfg(not(loom))]
pub use std::{
    sync::{atomic, Arc, Mutex, RwLock},
    thread,
};

/// `std::cell::UnsafeCell` wrapper with the same `with`/`with_mut` shape as
/// `loom::cell::UnsafeCell`, so callers need no cfg branches.
#[cfg(not(loom))]
pub struct UnsafeCell<T>(std::cell::UnsafeCell<T>);

#[cfg(not(loom))]
impl<T> UnsafeCell<T> {
    pub const fn new(v: T) -> Self {
        Self(std::cell::UnsafeCell::new(v))
    }

    #[inline(always)]
    pub fn with<R>(&self, f: impl FnOnce(*const T) -> R) -> R {
        f(self.0.get())
    }

    #[inline(always)]
    pub fn with_mut<R>(&self, f: impl FnOnce(*mut T) -> R) -> R {
        f(self.0.get())
    }
}
