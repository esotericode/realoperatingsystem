//! Test-only global allocator. A test can make large requests fail on its
//! own thread to rehearse running out of kernel heap.
extern crate std;
use core::{
    alloc::{GlobalAlloc, Layout},
    cell::Cell,
    ptr,
};
use std::alloc::System;

std::thread_local! {
    // A const-initialized Cell needs no destructor, so reading it never
    // allocates and works at any point in the thread's life.
    static LIMIT: Cell<usize> = const { Cell::new(usize::MAX) };
}

struct Scarce;
// SAFETY: forwards to the system allocator or fails with a null pointer,
// which GlobalAlloc permits for alloc and realloc.
unsafe impl GlobalAlloc for Scarce {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() > LIMIT.get() {
            return ptr::null_mut();
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        unsafe { System.dealloc(p, layout) }
    }
    unsafe fn realloc(&self, p: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if size > LIMIT.get() {
            return ptr::null_mut();
        }
        unsafe { System.realloc(p, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Scarce = Scarce;

/// Until the guard drops, this thread cannot allocate blocks over `bytes`.
pub struct Limit(());
pub fn limit(bytes: usize) -> Limit {
    LIMIT.set(bytes);
    Limit(())
}
impl Drop for Limit {
    fn drop(&mut self) {
        LIMIT.set(usize::MAX);
    }
}
