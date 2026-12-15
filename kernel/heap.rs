//! The kernel heap: Rust's global allocator over a fixed window that
//! Memory::map_heap backs with RAM at boot. The bookkeeping lives in
//! realos::heap. The window starts with the arena's bitmap, and unmapped
//! pages on both sides turn overruns into page faults. The crash reporter
//! never allocates, so it keeps working when the heap is full or corrupt.
use core::{
    alloc::{GlobalAlloc, Layout},
    cell::UnsafeCell,
    ptr,
    sync::atomic::{AtomicBool, Ordering},
};
use realos::{
    frames::PAGE,
    heap::{Arena, MAX_ALIGN, words},
};

struct Installed {
    base: usize,
    arena: Arena<'static>,
    #[cfg(feature = "fault-tests")]
    end: usize,
}

struct Heap {
    busy: AtomicBool,
    state: UnsafeCell<Option<Installed>>,
}

// SAFETY: there is one CPU. Only the foreground allocates; interrupt
// handlers do bounded work and must never allocate. `busy` turns a
// violation, or any reentry, into a panic before a second reference to
// the state exists.
unsafe impl Sync for Heap {}

#[global_allocator]
static HEAP: Heap = Heap {
    busy: AtomicBool::new(false),
    state: UnsafeCell::new(None),
};

impl Heap {
    fn with<R>(&self, f: impl FnOnce(&mut Option<Installed>) -> R) -> R {
        let reentered = self.busy.swap(true, Ordering::Acquire);
        assert!(
            !reentered,
            "Kernel heap reentered. Interrupt handlers must not allocate."
        );
        // SAFETY: the flag makes this the only reference until it clears.
        let result = f(unsafe { &mut *self.state.get() });
        self.busy.store(false, Ordering::Release);
        result
    }
}

// SAFETY: blocks come from the arena, which never hands out overlapping
// granules, inside a window that stays mapped read-write for the whole boot.
// Offsets honor the layout's alignment because the base is page aligned.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let address = self.with(|state| {
            let heap = state.as_mut()?;
            let offset = heap.arena.allocate(layout.size(), layout.align())?;
            Some(heap.base + offset)
        });
        address.map_or(ptr::null_mut(), ptr::with_exposed_provenance_mut)
    }

    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        let released = self.with(|state| {
            let heap = state.as_mut().ok_or("not installed")?;
            let offset = block.addr().wrapping_sub(heap.base);
            heap.arena.release(offset, layout.size())
        });
        if let Err(e) = released {
            panic!("Kernel heap: {e}");
        }
    }

    unsafe fn realloc(&self, block: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let resized = self.with(|state| {
            state.as_mut().is_some_and(|heap| {
                let offset = block.addr().wrapping_sub(heap.base);
                heap.arena.resize(offset, layout.size(), size)
            })
        });
        if resized {
            return block;
        }
        // SAFETY: the caller guarantees the new size is valid for this
        // alignment. Copy into the new block, then free the old one.
        unsafe {
            let new = self.alloc(Layout::from_size_align_unchecked(size, layout.align()));
            if !new.is_null() {
                ptr::copy_nonoverlapping(block, new, layout.size().min(size));
                self.dealloc(block, layout);
            }
            new
        }
    }
}

/// Hand a window to the allocator. The bitmap fills its first pages.
///
/// # Safety
/// `start..start + len` is page aligned, mapped read-write for the rest of
/// the boot and used by nothing else. Call once, on the boot CPU.
pub unsafe fn install(start: u64, len: u64) -> Result<(), &'static str> {
    let (start, len) = (start as usize, len as usize);
    let page = PAGE as usize;
    let count = words(len);
    let offset = (count * 8).next_multiple_of(page);
    if !start.is_multiple_of(page.max(MAX_ALIGN)) || offset >= len {
        return Err("invalid kernel heap window");
    }
    // SAFETY: the caller grants exclusive use of the window, which begins
    // with `offset` bytes reserved for these words. Arena::new zeroes them.
    let bits =
        unsafe { core::slice::from_raw_parts_mut(ptr::with_exposed_provenance_mut(start), count) };
    let arena = Arena::new(bits, len - offset)?;
    HEAP.with(|state| {
        if state.is_some() {
            return Err("kernel heap already installed");
        }
        *state = Some(Installed {
            base: start + offset,
            arena,
            #[cfg(feature = "fault-tests")]
            end: start + len,
        });
        Ok(())
    })
}

/// Bytes in use and the arena's capacity.
pub fn usage() -> Option<(usize, usize)> {
    HEAP.with(|state| state.as_ref().map(|h| (h.arena.used(), h.arena.size())))
}

/// First address past the window, where the guard page begins.
#[cfg(feature = "fault-tests")]
pub fn end() -> usize {
    HEAP.with(|state| state.as_ref().map_or(0, |h| h.end))
}
