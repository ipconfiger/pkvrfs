//! Panic containment and loop supervision shared by engine and kvcat (AV-06).
//!
//! `Contain` marks the current thread as "someone catches panics here" so a
//! panic hook can distinguish a contained failure from an uncontained one.

use std::cell::Cell;
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use futures::FutureExt;

thread_local! {
    static CONTAINED: Cell<bool> = const { Cell::new(false) };
}

pub fn contained() -> bool {
    CONTAINED.with(Cell::get)
}

struct ContainGuard(bool);
impl Drop for ContainGuard {
    fn drop(&mut self) {
        CONTAINED.with(|c| c.set(self.0));
    }
}

struct PanicCounts {
    total: u64,
    by_component: std::collections::BTreeMap<&'static str, u64>,
}

fn counts() -> &'static Mutex<PanicCounts> {
    static COUNTS: OnceLock<Mutex<PanicCounts>> = OnceLock::new();
    COUNTS.get_or_init(|| {
        Mutex::new(PanicCounts {
            total: 0,
            by_component: std::collections::BTreeMap::new(),
        })
    })
}

/// Record one contained panic under `component`. Logs `event=panic`.
pub fn note_panic(component: &'static str) {
    {
        let mut c = counts().lock().unwrap_or_else(|p| p.into_inner());
        c.total = c.total.saturating_add(1);
        *c.by_component.entry(component).or_insert(0) += 1;
    }
    let ctx = crate::obs::LogCtx::default();
    crate::obs::log_event("panic", "error", &ctx, component, &[]);
}

/// Total panics recorded in this process.
pub fn panic_total() -> u64 {
    counts().lock().unwrap_or_else(|p| p.into_inner()).total
}

/// Per-component panic counts.
pub fn panic_counts() -> Vec<(&'static str, u64)> {
    counts()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .by_component
        .iter()
        .map(|(k, v)| (*k, *v))
        .collect()
}

/// Asynchronous containment marker (does not catch by itself; wrap with
/// `catch_unwind`). Must be pinned to poll.
pub struct Contain<F> {
    pub f: F,
}

impl<F> Contain<F> {
    pub fn new(f: F) -> Self {
        Self { f }
    }
}

impl<F: Future> Future for Contain<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        // SAFETY: we only project to the single field and never move it.
        let this = unsafe { self.get_unchecked_mut() };
        let f = unsafe { Pin::new_unchecked(&mut this.f) };
        let prev = CONTAINED.with(|c| c.replace(true));
        let _guard = ContainGuard(prev);
        f.poll(cx)
    }
}

/// Mark the current thread contained while running a synchronous closure.
pub fn contain<R>(f: impl FnOnce() -> R) -> std::thread::Result<R> {
    let prev = CONTAINED.with(|c| c.replace(true));
    let _guard = ContainGuard(prev);
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
}

struct SplitMix64(u64);
impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn jitter(&mut self, base_ms: u64) -> u64 {
        let j = (self.next() % 41) as i64 - 20;
        let base = base_ms as i64;
        (base + base * j / 100).max(1) as u64
    }
}

/// Restart a loop after a contained panic with exponential backoff. Three
/// panics within five minutes call `give_up`.
pub async fn supervised<F, Fut, G>(
    name: &'static str,
    seed: u64,
    stop: Arc<AtomicBool>,
    give_up: G,
    mk: F,
) where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
    G: Fn(&'static str) + Send + 'static,
{
    let mut back = 100u64;
    let mut hits: VecDeque<tokio::time::Instant> = VecDeque::new();
    let mut rng = SplitMix64(seed);
    loop {
        let t0 = tokio::time::Instant::now();
        // Evaluate the factory inside the contained future as well: mk() itself
        // may panic, and AV-06 requires that panic to be counted and retried.
        let r = Contain::new(std::panic::AssertUnwindSafe(async { mk().await }))
            .catch_unwind()
            .await;
        if stop.load(Ordering::Relaxed) {
            return;
        }
        if r.is_err() {
            note_panic(name);
            hits.push_back(tokio::time::Instant::now());
            while hits
                .front()
                .is_some_and(|t| t.elapsed() > Duration::from_secs(300))
            {
                hits.pop_front();
            }
            if hits.len() >= 3 {
                give_up(name);
                return;
            }
        }
        if t0.elapsed() > Duration::from_secs(60) {
            back = 100;
        }
        tokio::time::sleep(Duration::from_millis(rng.jitter(back))).await;
        back = (back * 2).min(5_000);
    }
}

/// Spawn a supervised loop on the given runtime handle.
pub fn supervise<F, Fut, G>(
    h: &tokio::runtime::Handle,
    name: &'static str,
    seed: u64,
    stop: Arc<AtomicBool>,
    give_up: G,
    mk: F,
) -> tokio::task::JoinHandle<()>
where
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
    G: Fn(&'static str) + Send + 'static,
{
    h.spawn(supervised(name, seed, stop, give_up, mk))
}
