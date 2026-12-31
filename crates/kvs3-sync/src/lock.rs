//! Poison-recovering lock wrappers (AV-06, data-plane §1.4 rule 1).
//!
//! Every engine/kvcat lock that used to `lock().unwrap()` goes through these
//! types: a poisoned mutex returns its inner value instead of cascading a
//! panic, and the recovery is counted so the engine can enter FAILED.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

/// Number of times a poisoned lock was recovered (process-wide diagnostic).
/// Kept on the std atomic even under `--cfg loom` so the static is const-init.
pub static POISONED_TOTAL: AtomicU64 = AtomicU64::new(0);

type PoisonHook = Box<dyn Fn() + Send + Sync>;
static POISON_HOOK: OnceLock<PoisonHook> = OnceLock::new();

/// Install a process-wide callback invoked after any poisoned lock recovery
/// (AV-06: the engine uses it to enter FAILED immediately).
pub fn set_poison_hook(hook: impl Fn() + Send + Sync + 'static) {
    let _ = POISON_HOOK.set(Box::new(hook));
}

/// Record one poisoned-lock recovery by engine/kvcat raw `unwrap_or_else`
/// sites so the diagnostic counter includes them (AV-06).
pub fn note_poison() -> u64 {
    let n = POISONED_TOTAL.fetch_add(1, Ordering::Relaxed) + 1;
    if let Some(hook) = POISON_HOOK.get() {
        hook();
    }
    n
}

/// Free helper for locks that have not been migrated to `Lock` yet.
pub fn lock_or_recover<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(p) => {
            note_poison();
            p.into_inner()
        }
    }
}

#[cfg(not(loom))]
pub struct Lock<T>(std::sync::Mutex<T>);

#[cfg(not(loom))]
impl<T> Lock<T> {
    pub fn new(v: T) -> Self {
        Self(std::sync::Mutex::new(v))
    }

    pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
        lock_or_recover(&self.0)
    }

    pub fn get_mut(&mut self) -> &mut T {
        match self.0.get_mut() {
            Ok(v) => v,
            Err(p) => {
                note_poison();
                p.into_inner()
            }
        }
    }

    pub fn into_inner(self) -> T {
        match self.0.into_inner() {
            Ok(v) => v,
            Err(p) => {
                note_poison();
                p.into_inner()
            }
        }
    }
}

#[cfg(loom)]
pub struct Lock<T>(loom::sync::Mutex<T>);

#[cfg(loom)]
impl<T> Lock<T> {
    pub fn new(v: T) -> Self {
        Self(loom::sync::Mutex::new(v))
    }

    pub fn lock(&self) -> loom::sync::MutexGuard<'_, T> {
        self.0.lock().unwrap()
    }
}

#[cfg(not(loom))]
pub struct RwLk<T>(std::sync::RwLock<T>);

#[cfg(not(loom))]
impl<T> RwLk<T> {
    pub fn new(v: T) -> Self {
        Self(std::sync::RwLock::new(v))
    }

    pub fn read(&self) -> std::sync::RwLockReadGuard<'_, T> {
        match self.0.read() {
            Ok(g) => g,
            Err(p) => {
                note_poison();
                p.into_inner()
            }
        }
    }

    pub fn write(&self) -> std::sync::RwLockWriteGuard<'_, T> {
        match self.0.write() {
            Ok(g) => g,
            Err(p) => {
                note_poison();
                p.into_inner()
            }
        }
    }
}

#[cfg(loom)]
pub struct RwLk<T>(loom::sync::RwLock<T>);

#[cfg(loom)]
impl<T> RwLk<T> {
    pub fn new(v: T) -> Self {
        Self(loom::sync::RwLock::new(v))
    }

    pub fn read(&self) -> loom::sync::RwLockReadGuard<'_, T> {
        self.0.read().unwrap()
    }

    pub fn write(&self) -> loom::sync::RwLockWriteGuard<'_, T> {
        self.0.write().unwrap()
    }
}
