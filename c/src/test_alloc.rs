//! A global allocator for unit tests that detects deallocations with the wrong layout size.
//!
//! The system allocator ignores the size passed to `dealloc`, so freeing memory with the wrong
//! layout is undefined behavior that goes unnoticed in normal builds. This allocator records each
//! allocation's size in a header and counts mismatches on the current thread, so tests can assert
//! that an operation deallocated with correct layouts.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

struct LayoutCheckingAllocator;

#[global_allocator]
static ALLOCATOR: LayoutCheckingAllocator = LayoutCheckingAllocator;

thread_local! {
    static MISMATCHES: Cell<usize> = const { Cell::new(0) };
}

/// The header size and alignment used for the underlying allocation. The header is at least
/// large enough to hold the recorded size, and preserves the requested alignment.
fn header_layout(layout: Layout) -> (usize, usize) {
    let align = layout.align().max(std::mem::size_of::<usize>());
    (align, align)
}

unsafe impl GlobalAlloc for LayoutCheckingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let (header, align) = header_layout(layout);
        let Some(size) = layout.size().checked_add(header) else {
            return std::ptr::null_mut();
        };
        let Ok(full) = Layout::from_size_align(size, align) else {
            return std::ptr::null_mut();
        };
        // SAFETY: full has a non-zero size because header > 0.
        let base = unsafe { System.alloc(full) };
        if base.is_null() {
            return base;
        }
        // SAFETY: base points to at least header bytes, and header is a multiple of usize's
        // alignment, so the usize just before the returned pointer is in bounds and aligned.
        unsafe {
            let ptr = base.add(header);
            ptr.cast::<usize>().sub(1).write(layout.size());
            ptr
        }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let (header, align) = header_layout(layout);
        // SAFETY: ptr was returned by alloc, which wrote the size just before it.
        let recorded = unsafe { ptr.cast::<usize>().sub(1).read() };
        if recorded != layout.size() {
            // Ignore the error if the thread-local is unavailable during thread teardown.
            let _ = MISMATCHES.try_with(|count| count.set(count.get() + 1));
        }
        // SAFETY: this matches the layout used in alloc, using the recorded size.
        unsafe {
            System.dealloc(
                ptr.sub(header),
                Layout::from_size_align_unchecked(recorded + header, align),
            )
        };
    }
}

/// Returns the number of deallocations on the current thread whose layout size did not match
/// the size of the allocation.
pub(crate) fn layout_mismatches() -> usize {
    MISMATCHES.with(Cell::get)
}
