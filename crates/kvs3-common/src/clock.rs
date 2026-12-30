//! Process-wide monotonic millisecond clock shared by endpoints, HTTP,
//! row watches and the engine. Tests can inject a per-thread virtual clock.
use std::cell::Cell;
use std::sync::OnceLock;
use std::time::Instant;

static START: OnceLock<Instant> = OnceLock::new();

thread_local! {
    static TEST_NOW: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Milliseconds since the shared monotonic process origin. When a test clock
/// is installed on this thread, returns its injected value instead.
pub fn now_ms() -> u64 {
    if let Some(v) = TEST_NOW.with(|c| c.get()) {
        return v;
    }
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Install a virtual millisecond timestamp on this thread (for tests). The
/// guard restores the previous state on drop.
#[cfg(test)]
pub(crate) fn set_test_now_ms(ms: u64) -> TestClockGuard {
    let prev = TEST_NOW.with(|c| c.replace(Some(ms)));
    TestClockGuard { prev }
}

/// Update the injected timestamp while a test clock is installed.
#[cfg(test)]
pub(crate) fn set_test_now(ms: u64) {
    TEST_NOW.with(|c| c.set(Some(ms)));
}

pub struct TestClockGuard {
    prev: Option<u64>,
}
impl Drop for TestClockGuard {
    fn drop(&mut self) {
        TEST_NOW.with(|c| c.set(self.prev));
    }
}
