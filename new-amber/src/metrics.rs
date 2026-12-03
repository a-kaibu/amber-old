use serde::{Deserialize, Serialize};
use std::time::Instant;

#[derive(Debug, Copy, Clone, Serialize, Deserialize)]
pub struct Sample {
    pub milliseconds: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peak_heap_bytes: Option<usize>,
}

impl Sample {
    pub fn then(self, next: Self) -> Self {
        Self {
            milliseconds: self.milliseconds + next.milliseconds,
            peak_heap_bytes: self
                .peak_heap_bytes
                .zip(next.peak_heap_bytes)
                .map(|(a, b)| a.max(b)),
        }
    }
}

pub struct Span(Instant);

impl Span {
    pub fn start() -> Self {
        #[cfg(feature = "metrics")]
        heap::reset();
        Self(Instant::now())
    }

    pub fn finish(self) -> Sample {
        Sample {
            milliseconds: self.0.elapsed().as_secs_f64() * 1000.0,
            #[cfg(feature = "metrics")]
            peak_heap_bytes: Some(heap::peak()),
            #[cfg(not(feature = "metrics"))]
            peak_heap_bytes: None,
        }
    }
}

#[derive(Debug, Copy, Clone, Serialize)]
pub struct BuildTiming {
    pub encode: Sample,
    pub link: Sample,
}

#[cfg(feature = "metrics")]
mod heap {
    use std::{
        alloc::{GlobalAlloc, Layout, System},
        sync::atomic::{AtomicUsize, Ordering::Relaxed},
    };

    static LIVE: AtomicUsize = AtomicUsize::new(0);
    static PEAK: AtomicUsize = AtomicUsize::new(0);

    struct Counting;

    #[global_allocator]
    static ALLOCATOR: Counting = Counting;

    fn grow(size: usize) {
        let next = LIVE.fetch_add(size, Relaxed) + size;
        PEAK.fetch_max(next, Relaxed);
    }

    fn shrink(size: usize) {
        LIVE.fetch_sub(size, Relaxed);
    }

    pub fn reset() {
        PEAK.store(LIVE.load(Relaxed), Relaxed);
    }

    pub fn peak() -> usize {
        PEAK.load(Relaxed).max(LIVE.load(Relaxed))
    }

    // Delegates layout, memory ownership and zeroing to System. Counters
    // represent requested live allocations, including allocations made by
    // worker threads. They do not estimate allocator overhead or process RSS.
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let pointer = unsafe { System.alloc(layout) };
            if !pointer.is_null() {
                grow(layout.size());
            }
            pointer
        }

        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            let pointer = unsafe { System.alloc_zeroed(layout) };
            if !pointer.is_null() {
                grow(layout.size());
            }
            pointer
        }

        unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
            unsafe { System.dealloc(pointer, layout) };
            shrink(layout.size());
        }

        unsafe fn realloc(&self, pointer: *mut u8, old: Layout, size: usize) -> *mut u8 {
            let pointer = unsafe { System.realloc(pointer, old, size) };
            if !pointer.is_null() {
                if size >= old.size() {
                    grow(size - old.size());
                } else {
                    shrink(old.size() - size);
                }
            }
            pointer
        }
    }
}
