//! Sole owner of free RAM. The allocator only runs in the foreground.
//! Nothing here reclaims the bootloader, its page tables, stacks or ACPI.
use crate::{
    boot,
    console::{Console, Ink},
    hardware::Serial,
};
use core::{fmt::Write, ptr};
use realos::frames::{Frame, Layout, PAGE, Pool, Region};

mod paging;
#[cfg(feature = "fault-tests")]
pub use paging::thread_stack;
pub use paging::{thread_guard, thread_stack_at};

pub struct Memory {
    root: Option<realos::paging::Root>,
    base: u64,
    pool: Pool<'static>,
    // Start and length of the heap window, once mapped.
    heap: Option<(u64, u64)>,
    // Frames given to devices for DMA, and pages used in the device window.
    dma: usize,
    devices: u64,
    // Other CPUs whose stacks are mapped, numbered 1 up to this, and the
    // frames behind those stacks.
    cpus: usize,
    stack_frames: usize,
    // Thread slots whose stacks are mapped, as bits, and their frames.
    thread_stacks: u128,
    thread_frames: usize,
}

impl Memory {
    /// # Safety
    /// Call exactly once on the boot processor. The direct mapping of RAM
    /// must remain present for the lifetime of every frame and its bitmap.
    pub unsafe fn initialize() -> Self {
        let base = boot::direct_map();
        let layout = Layout::plan(boot::map().iter().map(|e| Region {
            base: e.base,
            length: e.length,
            usable: e.entry_type == limine::memory_map::EntryType::USABLE,
        }))
        .expect("invalid physical memory map");
        base.checked_add(layout.highest_end())
            .expect("direct map overflow");
        let (start, pages) = layout.storage();
        let words = ptr::with_exposed_provenance_mut::<u64>((base + start) as usize);
        let count = pages * (PAGE as usize / 8);
        // SAFETY: plan validated and permanently excluded this aligned
        // subrange of usable RAM. Initialize it before making a Rust slice.
        let bitmap = unsafe {
            words.write_bytes(0, count);
            core::slice::from_raw_parts_mut(words, count)
        };
        let pool = layout.init(bitmap).expect("frame bitmap unavailable");
        let _ = writeln!(
            Serial,
            "[memory] {} frames, {pages} metadata pages",
            pool.total()
        );
        Self {
            base,
            pool,
            root: None,
            heap: None,
            dma: 0,
            devices: 0,
            cpus: 0,
            stack_frames: 0,
            thread_stacks: 0,
            thread_frames: 0,
        }
    }
    pub fn status(&self, c: &mut Console) {
        let _ = writeln!(
            c,
            "4 KiB frames   {} free / {} managed",
            self.pool.free(),
            self.pool.total()
        );
        let _ = writeln!(
            c,
            "Frame bitmap   {} KiB reserved",
            self.pool.metadata_pages() * 4
        );
        if let (Some((_, len)), Some((used, _))) = (self.heap, crate::heap::usage()) {
            let _ = writeln!(
                c,
                "Kernel heap    {} KiB used / {} MiB reserved",
                used.div_ceil(1024),
                len >> 20
            );
        }
        if self.cpus > 0 {
            let _ = writeln!(
                c,
                "CPU stacks     {} CPUs, {} frames",
                self.cpus, self.stack_frames
            );
        }
        if self.thread_stacks != 0 {
            let _ = writeln!(
                c,
                "Thread stacks  {} slots, {} frames",
                self.thread_stacks.count_ones(),
                self.thread_frames
            );
        }
        if self.dma > 0 {
            let _ = writeln!(
                c,
                "Disk buffers   {} frames, {} KiB",
                self.dma,
                self.dma * PAGE as usize / 1024
            );
        }
    }
    /// A zeroed frame for device DMA, held for the rest of the boot: its
    /// physical address and its address in the direct map.
    pub fn dma_page(&mut self) -> Option<(u64, *mut u8)> {
        let frame = self.pool.allocate()?;
        let p = self.pointer(&frame).cast::<u8>();
        // SAFETY: a fresh, exclusively owned frame in the direct map. The
        // dropped token keeps it reserved, so no other owner can appear.
        unsafe { p.write_bytes(0, PAGE as usize) };
        self.dma += 1;
        Some((frame.address(), p))
    }
    fn pointer(&self, f: &Frame) -> *mut u64 {
        ptr::with_exposed_provenance_mut((self.base + f.address()) as usize)
    }
    // Two passes over the entire batch, with different contents at every
    // address. A read immediately following its own write would miss aliases.
    fn verify(&self, frames: &[Option<Frame>]) -> bool {
        for mask in [0x55aa_55aa_55aa_55aa, 0xaa55_aa55_aa55_aa55] {
            for read in [false, true] {
                for f in frames.iter().flatten() {
                    let p = self.pointer(f);
                    for i in 0..PAGE as usize / 8 {
                        let value = mask ^ (f.address() + i as u64 * 8);
                        // SAFETY: these exclusive frames are held for both
                        // passes. Each aligned access stays in its page.
                        unsafe {
                            if read {
                                if p.add(i).read_volatile() != value {
                                    return false;
                                }
                            } else {
                                p.add(i).write_volatile(value);
                            }
                        }
                    }
                }
            }
        }
        true
    }
    pub fn probe(&mut self, count: usize) -> Result<(), &'static str> {
        let mut batch: [Option<Frame>; 256] = [const { None }; 256];
        let frames = batch.get_mut(..count).ok_or("Too many scratch frames.")?;
        let before = self.pool.free();
        let full = frames.iter_mut().all(|f| {
            *f = self.pool.allocate();
            f.is_some()
        });
        let verified = full && self.verify(frames);
        for frame in frames.iter_mut().filter_map(Option::take) {
            // SAFETY: the allocation is still private until release.
            unsafe { self.pointer(&frame).write_bytes(0, PAGE as usize / 8) };
            self.pool
                .release(frame)
                .expect("allocator ownership violation");
        }
        assert_eq!(self.pool.free(), before, "scratch frame leak");
        if !full {
            Err("Insufficient free frames. All scratch frames returned.")
        } else if !verified {
            Err("RAM verification failed. All scratch frames returned.")
        } else {
            Ok(())
        }
    }
    pub fn stress(&mut self, c: &mut Console, args: &str) {
        let n = if args.is_empty() {
            64
        } else {
            args.parse().unwrap_or(0)
        };
        if !(1..=256).contains(&n) {
            c.text(Ink::Error, "Choose 1 to 256 scratch frames.\n");
            return;
        }
        match self.probe(n) {
            Ok(()) => {
                let _ = writeln!(c, "Verified and released {n} frames ({} KiB).", n * 4);
            }
            Err(e) => {
                c.styled(Ink::Error, format_args!("{e}\n"));
            }
        }
        self.status(c);
    }
}
