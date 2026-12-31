#![no_main]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use kvs3_common::snapfmt::{
    decode_snapshot_bytes, encode_snapshot_bf16, encode_snapshot_binary_parts, Filter,
};
use libfuzzer_sys::fuzz_target;

struct CountingAlloc;

static ALLOCATED: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATED.fetch_add(layout.size(), Ordering::Relaxed);
        System.alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout)
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOCATED.fetch_add(layout.size(), Ordering::Relaxed);
        System.alloc_zeroed(layout)
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size > layout.size() {
            ALLOCATED.fetch_add(new_size - layout.size(), Ordering::Relaxed);
        }
        System.realloc(ptr, layout, new_size)
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fuzz_target!(|data: &[u8]| {
    ALLOCATED.store(0, Ordering::Relaxed);
    if let Ok(decoded) = decode_snapshot_bytes(data) {
        let bin = match &decoded.filter {
            None => encode_snapshot_binary_parts(
                &decoded.ns,
                decoded.seq,
                decoded.keys,
                decoded.built_at_ms,
                None,
            ),
            Some(Filter::Fuse16(f)) => encode_snapshot_binary_parts(
                &decoded.ns,
                decoded.seq,
                decoded.keys,
                decoded.built_at_ms,
                Some(f),
            ),
            Some(Filter::Bf16(f)) => Ok(encode_snapshot_bf16(
                &decoded.ns,
                decoded.seq,
                decoded.keys,
                decoded.built_at_ms,
                decoded.timeline,
                f,
            )),
        };
        if let Ok(bin) = bin {
            let again = decode_snapshot_bytes(&bin).expect("decode re-encoded snapshot");
            assert_eq!(decoded, again);
        }
    }
    let used = ALLOCATED.load(Ordering::Relaxed);
    assert!(
        used <= 4 * data.len() + 1024 * 1024,
        "allocation budget exceeded: {used} bytes for {} input bytes",
        data.len()
    );
});
