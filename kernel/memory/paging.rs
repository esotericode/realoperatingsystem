//! Own the address space after firmware discovery. See Intel SDM vol. 3
//! (paging and TLB invalidation) and Limine's memory layout and PAT rules.
use super::*;
use crate::descriptors::{self, Stack};
use alloc::vec::Vec;
use core::arch::{asm, x86_64::__cpuid};
use core::sync::atomic::{Ordering::SeqCst, compiler_fence};
use limine::memory_map::EntryType;
use realos::paging::{Kind, Root, Store};
type Result<T> = core::result::Result<T, &'static str>;
const DEVICES: u64 = 0xffff_ffff_c000_0000;
// The heap window sits 2 GiB below the kernel image, far above any direct
// mapping of RAM. Mapping refuses to overlap existing entries regardless.
const HEAP: u64 = 0xffff_ffff_0000_0000;
// The 4 GiB below the heap hold one slot per other CPU, by CPU number,
// with that CPU's stacks between unmapped guard pages. Slot 0 holds the
// temporary mapping that releases CPUs from Limine, and nothing after.
const CPUS: u64 = 0xffff_fffe_0000_0000;
const SLOT: u64 = 256 * 1024;
const SLOTS: usize = ((HEAP - CPUS) / SLOT) as usize;
const RELEASE_PAGES: usize = (SLOT / PAGE) as usize - 1;
// Other CPUs run the idle loop and short jobs. The IST stacks match the
// boot CPU's.
const KERNEL_STACK: u64 = 64 * 1024;
const IST_STACK: u64 = 32 * 1024;
// The 4 GiB below the CPU slots hold one slot per thread, by thread slot
// number: an unmapped guard page, the stack, then unmapped pages up to
// the next slot. A slot's stack is mapped when a thread first needs it
// and stays mapped for the next thread in that slot, because unmapping
// would need every CPU to flush its TLB. The shell keeps the boot stack.
const THREADS: u64 = CPUS - (1 << 32);
const THREAD_SLOT: u64 = 128 * 1024;
const THREAD_STACK: u64 = 64 * 1024;
/// Slots whose stacks Memory tracks.
const THREAD_SLOTS: usize = 128;
const _: () = assert!(crate::threads::MAX <= THREAD_SLOTS);
const _: () = assert!(THREAD_SLOTS as u64 * THREAD_SLOT <= CPUS - THREADS);
const _: () = assert!(PAGE + THREAD_STACK + PAGE <= THREAD_SLOT);

/// Thread slot `slot`'s stack, mapped or not.
pub fn thread_stack(slot: usize) -> Stack {
    let bottom = THREADS + slot as u64 * THREAD_SLOT + PAGE;
    Stack {
        name: "Thread",
        bottom,
        top: bottom + THREAD_STACK,
    }
}

// The slot whose part of the window holds `address`.
fn thread_slot(address: u64) -> Option<usize> {
    let slot = (address.checked_sub(THREADS)? / THREAD_SLOT) as usize;
    (slot < crate::threads::MAX).then_some(slot)
}

/// The thread slot whose stack holds `address`, for crash reports.
pub fn thread_stack_at(address: u64) -> Option<usize> {
    let slot = thread_slot(address)?;
    let stack = thread_stack(slot);
    (stack.bottom..stack.top).contains(&address).then_some(slot)
}

/// The thread slot whose guard page holds `address`: the page below its
/// stack or the page above. For crash reports.
pub fn thread_guard(address: u64) -> Option<usize> {
    let slot = thread_slot(address)?;
    let stack = thread_stack(slot);
    let below = stack.bottom - PAGE..stack.bottom;
    let above = stack.top..stack.top + PAGE;
    (below.contains(&address) || above.contains(&address)).then_some(slot)
}

/// CPU `number`'s stacks in its slot, each after an unmapped guard page.
fn cpu_stacks(number: usize) -> [Stack; 5] {
    let mut at = CPUS + number as u64 * SLOT + PAGE;
    descriptors::NAMES.map(|name| {
        let size = if name == "Kernel" {
            KERNEL_STACK
        } else {
            IST_STACK
        };
        let stack = Stack {
            name,
            bottom: at,
            top: at + size,
        };
        at += size + PAGE;
        stack
    })
}
const _: () = assert!(PAGE + KERNEL_STACK + 4 * IST_STACK + 5 * PAGE < SLOT);
// A quarter of free frames in whole MiB, from 1 MiB up to 64 MiB.
const HEAP_UNIT: usize = (1 << 20) / PAGE as usize;
const HEAP_MAX: usize = 64 * HEAP_UNIT;

unsafe extern "C" {
    static image_base: u8;
    static text_start: u8;
    static rodata_start: u8;
    static data_start: u8;
    static tables_start: u8;
    static stacks_start: u8;
    static image_end: u8;
}

// This backend is private. Only our own tree ever supplies addresses to
// read/write. Every table begins zeroed, comes from the pool, stays in
// the direct map and is never released. The CPU may set A/D bits.
struct Tables<'a> {
    base: u64,
    pool: &'a mut Pool<'static>,
}
impl Store for Tables<'_> {
    fn allocate(&mut self) -> Option<u64> {
        let frame = self.pool.allocate()?;
        let p = ptr::with_exposed_provenance_mut::<u64>((self.base + frame.address()) as usize);
        // SAFETY: fresh exclusively owned, aligned page in the direct map.
        unsafe { p.write_bytes(0, 512) };
        // Other CPUs may walk these tables. Keep the zeroing before the
        // entry that links the new table. x86 keeps stores in order.
        compiler_fence(SeqCst);
        Some(frame.address())
    }
    fn read(&self, page: u64, index: usize) -> u64 {
        let p = ptr::with_exposed_provenance::<u64>((self.base + page) as usize);
        // SAFETY: private table and 9-bit index from the page walker.
        unsafe { p.add(index).read_volatile() }
    }
    fn write(&mut self, page: u64, index: usize, value: u64) {
        let p = ptr::with_exposed_provenance_mut::<u64>((self.base + page) as usize);
        // SAFETY: aligned u64 in a private table. Only the foreground
        // that owns Memory writes, and only entries that are not present,
        // so no CPU can hold a translation they replace.
        unsafe { p.add(index).write_volatile(value) }
    }
}

fn sections() -> [(u64, u64, Kind); 5] {
    let start = (&raw const image_base) as u64;
    let text = (&raw const text_start) as u64;
    let ro = (&raw const rodata_start) as u64;
    let data = (&raw const data_start) as u64;
    let tables = (&raw const tables_start) as u64;
    let end = (&raw const stacks_start) as u64;
    [
        (start, text, Kind::ReadOnly),
        (text, ro, Kind::Code),
        (ro, data, Kind::ReadOnly),
        (data, tables, Kind::Data),
        (tables, end, Kind::ReadOnly),
    ]
}

// Mapped stack pages between unmapped guards.
fn guarded(root: &Root, s: &Tables<'_>, stack: &Stack, page: impl Fn(u64) -> bool) -> bool {
    root.matches(s, stack.bottom - PAGE, None)
        && root.matches(s, stack.top, None)
        && (stack.bottom..stack.top).step_by(PAGE as usize).all(page)
}

fn check(root: &Root, s: &Tables<'_>, cpus: usize, threads: u128) -> bool {
    let (base, phys) = boot::image();
    let good = |va, kind| {
        let pa = phys + (va - base);
        root.matches(s, va, Some((pa, kind))) && root.matches(s, s.base + pa, None)
    };
    if !root.matches(s, 0, None) {
        return false;
    }
    for (lo, hi, kind) in sections() {
        if !(lo..hi).step_by(PAGE as usize).all(|v| good(v, kind)) {
            return false;
        }
    }
    let frame = |v| {
        root.translate(s, v)
            .is_some_and(|pa| root.matches(s, v, Some((pa, Kind::Data))))
    };
    descriptors::stacks()
        .iter()
        .all(|stack| guarded(root, s, stack, |v| good(v, Kind::Data)))
        && (1..=cpus).all(|n| cpu_stacks(n).iter().all(|st| guarded(root, s, st, frame)))
        && (0..=RELEASE_PAGES as u64).all(|i| root.matches(s, CPUS + i * PAGE, None))
        && (0..THREAD_SLOTS).all(|n| {
            let stack = thread_stack(n);
            if threads & 1 << n != 0 {
                guarded(root, s, &stack, frame)
            } else {
                (stack.bottom..stack.top)
                    .step_by(PAGE as usize)
                    .all(|v| root.matches(s, v, None))
            }
        })
}

// Limine attributes for the selected framebuffer. Keep the actual pitch,
// including padding. No other video memory needs to be accessed.
fn framebuffer(base: u64) -> Result<(u64, u64)> {
    let fb = boot::framebuffer();
    let start = (fb.addr() as u64)
        .checked_sub(base)
        .ok_or("framebuffer outside direct map")?;
    let end = start
        .checked_add(fb.pitch() * fb.height())
        .ok_or("framebuffer overflow")?;
    if !boot::map().iter().any(|e| {
        e.entry_type == EntryType::FRAMEBUFFER
            && start >= e.base
            && end <= e.base.saturating_add(e.length)
    }) {
        return Err("framebuffer outside video memory");
    }
    let lo = start & !(PAGE - 1);
    let hi = end
        .checked_add(PAGE - 1)
        .ok_or("framebuffer rounding overflow")?
        & !(PAGE - 1);
    Ok((lo, hi - lo))
}

// Physical address bits (CPUID 0x80000008), or 36 without that leaf.
fn physical_width() -> u32 {
    if __cpuid(0x80000000).eax >= 0x80000008 {
        __cpuid(0x80000008).eax & 0xff
    } else {
        36
    }
}

fn control() -> (u64, u64, u64) {
    let (cr0, cr3, cr4): (u64, u64, u64);
    // SAFETY: read-only privileged queries on our boot processor.
    unsafe {
        asm!("mov {}, cr0","mov {}, cr3","mov {}, cr4", out(reg) cr0, out(reg) cr3,
             out(reg) cr4, options(nostack, preserves_flags));
    }
    (cr0, cr3, cr4)
}
fn nx_enabled() -> bool {
    let efer: u32;
    // SAFETY: EFER exists in long mode. Require the NX feature first.
    if __cpuid(0x80000001).edx & (1 << 20) == 0 {
        return false;
    }
    unsafe {
        asm!("rdmsr",in("ecx") 0xc0000080u32, out("eax") efer, out("edx") _, options(nostack,preserves_flags));
    }
    efer & (1 << 11) != 0
}

impl Memory {
    /// # Safety
    /// Called once with IF clear on the sole CPU, on the linked stack and
    /// after installing the GDT, IDT and TSS. Firmware tables have been read.
    pub unsafe fn activate(&mut self) -> Result<()> {
        let (cr0, old, cr4) = control();
        if self.root.is_some() || cr4 & (1 << 12) != 0 {
            return Err("expected initial four-level paging");
        }
        if cr0 & (1 << 16) == 0 || !nx_enabled() {
            return Err("write protection and NX required");
        }
        let width = physical_width();
        let (base, phys) = boot::image();
        let end = (&raw const image_end) as u64;
        let physical_end = phys
            .checked_add(end.checked_sub(base).ok_or("bad kernel extent")?)
            .ok_or("bad kernel address")?;
        if base != (&raw const image_base) as u64
            || !phys.is_multiple_of(PAGE)
            || self.base.checked_add(physical_end).is_none_or(|v| v > base)
        {
            return Err("invalid kernel placement");
        }
        let mut s = Tables {
            base: self.base,
            pool: &mut self.pool,
        };
        let mut root = Root::new(&mut s, width)?;
        for (lo, hi, kind) in sections() {
            root.map(&mut s, lo, phys + (lo - base), hi - lo, kind)?;
        }
        for stack in descriptors::stacks() {
            root.map(
                &mut s,
                stack.bottom,
                phys + (stack.bottom - base),
                stack.top - stack.bottom,
                Kind::Data,
            )?;
        }
        // Nothing from firmware remains live except read-only boot responses
        // and the panel. Exclude the whole executable from this second mapping.
        let mut direct = |pa: u64, len: u64, kind| {
            let va = self.base.checked_add(pa).ok_or("direct map overflow")?;
            if va.checked_add(len).is_none_or(|v| v > base)
                || (pa < physical_end && pa + len > phys)
            {
                return Err("direct map overlaps kernel");
            }
            root.map(&mut s, va, pa, len, kind)
        };
        for e in boot::map() {
            match e.entry_type {
                EntryType::USABLE => direct(e.base, e.length, Kind::Data)?,
                EntryType::BOOTLOADER_RECLAIMABLE => direct(e.base, e.length, Kind::ReadOnly)?,
                _ => {}
            }
        }
        let (fb, len) = framebuffer(self.base)?;
        let cache = if __cpuid(1).edx & (1 << 16) != 0 {
            Kind::Framebuffer
        } else {
            Kind::Device
        };
        direct(fb, len, cache)?;
        if !check(&root, &s, 0, 0)
            || !root.matches(&s, self.base + fb, Some((fb, cache)))
            || old == root.address()
        {
            return Err("failed new page table audit");
        }
        let _ = writeln!(
            Serial,
            "[paging] replacing {old:#x} with {:#x}",
            root.address()
        );
        // SAFETY: both roots map the same running code, stacks and CPU
        // tables. Clear PGE to invalidate any global translations as well.
        unsafe {
            asm!("mov cr4, {flush}", "mov cr3, {new}", "mov cr4, {original}",
                flush=in(reg) cr4 & !(1u64<<7), new=in(reg) root.address(), original=in(reg) cr4,
                options(nostack,preserves_flags));
        }
        if control().1 != root.address() {
            return Err("page table switch failed");
        }
        let _ = writeln!(
            Serial,
            "[paging] {} table frames, WP + NX, guards verified",
            root.pages()
        );
        self.root = Some(root);
        Ok(())
    }

    /// Map an APIC's register page uncached for the rest of the boot: the
    /// I/O APIC at `index` 0, the local APIC at 1. Each is mapped once.
    pub fn map_apic(&mut self, index: u64, page: u64) -> Result<usize> {
        if index > 1 {
            return Err("bad APIC page slot");
        }
        if !(0x100000..(1u64 << 36)).contains(&page) || !page.is_multiple_of(PAGE) {
            return Err("bad APIC register address");
        }
        if boot::map().iter().any(|e| {
            e.entry_type != EntryType::RESERVED
                && e.base < page + PAGE
                && e.base.saturating_add(e.length) > page
        }) {
            return Err("APIC page conflicts with boot memory");
        }
        let mut store = Tables {
            base: self.base,
            pool: &mut self.pool,
        };
        let root = self.root.as_mut().ok_or("missing kernel page tables")?;
        let va = DEVICES + index * PAGE;
        // Refuses a second mapping of either slot, so the two pages never
        // alias each other.
        root.map(&mut store, va, page, PAGE, Kind::Device)?;
        // The entry was not present before, so no TLB flush is needed
        // (SDM vol. 3, 4.10.4.3).
        Ok(va as usize)
    }

    /// Map a device's register pages uncached for the rest of the boot.
    /// Windows follow the APIC pages, each with an unmapped page after it.
    pub fn map_registers(&mut self, physical: u64, len: u64) -> Result<usize> {
        // 16 pages for the APIC window, then 1 MiB for other devices.
        const FIRST: u64 = 16;
        const LAST: u64 = 256;
        let pages = len.div_ceil(PAGE);
        let end = physical.checked_add(pages * PAGE);
        if pages == 0
            || !physical.is_multiple_of(PAGE)
            || physical < 0x100000
            || end.is_none_or(|end| end > 1 << physical_width())
        {
            return Err("bad device register address");
        }
        if boot::map().iter().any(|e| {
            e.entry_type != EntryType::RESERVED
                && e.entry_type != boot::RESERVED_MAPPED
                && e.base < physical + pages * PAGE
                && e.base.saturating_add(e.length) > physical
        }) {
            return Err("device registers overlap boot memory");
        }
        if FIRST + self.devices + pages > LAST {
            return Err("device register window full");
        }
        let mut store = Tables {
            base: self.base,
            pool: &mut self.pool,
        };
        let root = self.root.as_mut().ok_or("missing kernel page tables")?;
        let va = DEVICES + (FIRST + self.devices) * PAGE;
        root.map(&mut store, va, physical, pages * PAGE, Kind::Device)?;
        // The entries were not present before, so no TLB flush is needed
        // (SDM vol. 3, 4.10.4.3). The page after the window stays unmapped.
        self.devices += pages + 1;
        let _ = writeln!(Serial, "[paging] device {physical:#x} at {va:#x}");
        Ok(va as usize)
    }

    /// Back the heap window with free frames and return its extent. The
    /// window is fixed for the whole boot, so the allocator never edits page
    /// tables. Pages on both sides stay unmapped as guards.
    pub fn map_heap(&mut self) -> Result<(u64, u64)> {
        let pages = (self.pool.free() / 4).min(HEAP_MAX) / HEAP_UNIT * HEAP_UNIT;
        if self.heap.is_some() {
            return Err("kernel heap already mapped");
        }
        if pages == 0 {
            return Err("not enough free RAM for the kernel heap");
        }
        let mut store = Tables {
            base: self.base,
            pool: &mut self.pool,
        };
        let root = self.root.as_mut().ok_or("missing kernel page tables")?;
        for page in 0..pages as u64 {
            // Each frame stays reserved for the whole boot.
            let frame = store.pool.allocate().ok_or("out of frames for the heap")?;
            root.map(
                &mut store,
                HEAP + page * PAGE,
                frame.address(),
                PAGE,
                Kind::Data,
            )?;
        }
        let len = pages as u64 * PAGE;
        if !root.matches(&store, HEAP - PAGE, None) || !root.matches(&store, HEAP + len, None) {
            return Err("kernel heap guard pages are mapped");
        }
        // Every new entry was previously not present, and the CPU never
        // caches those, so no TLB invalidation is needed (SDM vol. 3, 4.10.4.3).
        self.heap = Some((HEAP, len));
        let _ = writeln!(Serial, "[heap] {} KiB at {HEAP:#x}", len / 1024);
        Ok((HEAP, len))
    }

    /// The kernel's page tables, for other CPUs to load.
    pub fn root(&self) -> u64 {
        self.root.as_ref().map_or(0, Root::address)
    }

    /// Map CPU `number`'s stacks from free frames for the rest of the
    /// boot. The CPU may still arrive after the boot CPU stops waiting,
    /// so they are never reclaimed.
    pub fn map_cpu(&mut self, number: usize) -> Result<[Stack; 5]> {
        if number != self.cpus + 1 || number >= SLOTS {
            return Err("CPU outside the stack window");
        }
        let stacks = cpu_stacks(number);
        let mut store = Tables {
            base: self.base,
            pool: &mut self.pool,
        };
        let root = self.root.as_mut().ok_or("missing kernel page tables")?;
        for stack in &stacks {
            for page in (stack.bottom..stack.top).step_by(PAGE as usize) {
                // Each frame stays reserved for the whole boot.
                let frame = store
                    .pool
                    .allocate()
                    .ok_or("out of frames for CPU stacks")?;
                root.map(&mut store, page, frame.address(), PAGE, Kind::Data)?;
                self.stack_frames += 1;
            }
        }
        // The entries were not present before, and no other CPU uses
        // these tables yet, so no TLB needs flushing.
        self.cpus = number;
        Ok(stacks)
    }

    /// Map thread slot `slot`'s stack, unless an earlier thread in that
    /// slot already has. Its frames stay mapped for later threads in the
    /// slot. Call from the foreground that owns Memory.
    pub fn map_thread_stack(&mut self, slot: usize) -> Result<Stack> {
        let stack = thread_stack(slot);
        if slot >= crate::threads::MAX {
            return Err("thread slot outside the stack window");
        }
        if self.thread_stacks & 1 << slot != 0 {
            return Ok(stack);
        }
        let pages = ((stack.top - stack.bottom) / PAGE) as usize;
        // The stack and at most three new tables. Failing part way would
        // strand the mapped part, so make sure the frames exist first.
        if self.pool.free() < pages + 3 {
            return Err("Not enough free memory for a thread stack.");
        }
        let mut store = Tables {
            base: self.base,
            pool: &mut self.pool,
        };
        let root = self.root.as_mut().ok_or("missing kernel page tables")?;
        for page in (stack.bottom..stack.top).step_by(PAGE as usize) {
            let frame = store
                .pool
                .allocate()
                .ok_or("out of frames for a thread stack")?;
            root.map(&mut store, page, frame.address(), PAGE, Kind::Data)?;
            self.thread_frames += 1;
        }
        // No CPU used these addresses, and x86 does not cache entries
        // that are not present, so no TLB needs flushing.
        self.thread_stacks |= 1 << slot;
        Ok(stack)
    }

    /// Lend `write` a writable alias of each 32-byte bootloader record at
    /// `records`, which are direct-map addresses. Limine's MP entries need
    /// one write each, but the direct map keeps loader memory read-only.
    /// The aliases are removed before this returns. Only this CPU uses
    /// the kernel's page tables meanwhile, so flushing its own TLB
    /// retires them.
    pub fn write_loader(&mut self, records: &[u64], write: impl FnOnce(&[u64])) -> Result<()> {
        let mut pages = Vec::with_capacity(records.len());
        for &record in records {
            let pa = record
                .checked_sub(self.base)
                .ok_or("record outside direct map")?;
            if pa % PAGE + 32 > PAGE {
                return Err("record crosses a page");
            }
            pages.push(pa & !(PAGE - 1));
        }
        pages.sort_unstable();
        pages.dedup();
        if pages.len() > RELEASE_PAGES {
            return Err("too many loader pages");
        }
        if !pages.iter().all(|&page| {
            boot::map().iter().any(|e| {
                e.entry_type == EntryType::BOOTLOADER_RECLAIMABLE
                    && e.base <= page
                    && page + PAGE <= e.base.saturating_add(e.length)
            })
        }) {
            return Err("record outside loader memory");
        }
        let mut store = Tables {
            base: self.base,
            pool: &mut self.pool,
        };
        let root = self.root.as_mut().ok_or("missing kernel page tables")?;
        let alias = |page: u64| CPUS + pages.binary_search(&page).unwrap_or(0) as u64 * PAGE;
        let mut mapped = 0;
        let outcome = pages.iter().try_for_each(|&page| {
            root.map(&mut store, alias(page), page, PAGE, Kind::Data)?;
            mapped += 1;
            Ok(())
        });
        if outcome.is_ok() {
            let aliases: Vec<u64> = records
                .iter()
                .map(|&record| {
                    let pa = record - self.base;
                    alias(pa & !(PAGE - 1)) + pa % PAGE
                })
                .collect();
            write(&aliases);
        }
        // Remove whatever was mapped, even after a failure.
        for &page in &pages[..mapped] {
            root.unmap(&mut store, alias(page), PAGE)?;
            // SAFETY: invalidate this CPU's translation of a removed page.
            // No other CPU has loaded these tables yet.
            unsafe { asm!("invlpg [{}]", in(reg) alias(page), options(nostack, preserves_flags)) };
        }
        outcome?;
        let _ = writeln!(
            Serial,
            "[paging] {} loader pages written and unmapped",
            pages.len()
        );
        Ok(())
    }

    pub fn audit(&mut self) -> Result<usize> {
        let (cr0, cr3, _) = control();
        let root = self.root.as_ref().unwrap();
        let store = Tables {
            base: self.base,
            pool: &mut self.pool,
        };
        if cr3 != root.address()
            || cr0 & (1 << 16) == 0
            || !nx_enabled()
            || !check(root, &store, self.cpus, self.thread_stacks)
        {
            return Err("Kernel protection check failed.");
        }
        if let Some((start, len)) = self.heap
            && (!root.matches(&store, start - PAGE, None)
                || !root.matches(&store, start + len, None))
        {
            return Err("Kernel heap guard check failed.");
        }
        Ok(root.pages())
    }

    pub fn protection(&mut self, c: &mut Console) {
        let pages = match self.audit() {
            Ok(pages) => pages,
            Err(e) => {
                c.styled(Ink::Error, format_args!("{e}\n"));
                return;
            }
        };
        let (_, cr3, _) = control();
        c.text(Ink::Heading, "Kernel memory protections\n");
        let _ = writeln!(c, "Page tables    {pages} frames    CR3 {cr3:#x}");
        let _ = writeln!(c, "Text           Read + execute    No writable alias");
        let _ = writeln!(
            c,
            "Constants      Read only         IDT and boot CPU GDT/TSS read only"
        );
        let _ = writeln!(c, "Data           Read + write      No execution\n");
        for stack in descriptors::stacks() {
            let _ = writeln!(
                c,
                "{:<15}{:>3} KiB    Both guards unmapped",
                stack.name,
                (stack.top - stack.bottom) / 1024
            );
        }
        if self.cpus > 0 {
            let _ = writeln!(
                c,
                "{:<15}{:>3} x 5 stacks    All guards unmapped",
                "Other CPUs", self.cpus
            );
        }
        let threads = self.thread_stacks.count_ones();
        if threads > 0 {
            let _ = writeln!(
                c,
                "{:<15}{:>3} x {} KiB    All guards unmapped",
                "Thread stacks",
                threads,
                THREAD_STACK / 1024
            );
        }
        if let Some((_, len)) = self.heap {
            let _ = writeln!(
                c,
                "{:<15}{:>3} MiB    Both guards unmapped",
                "Kernel heap",
                len >> 20
            );
        }
        c.text(Ink::Prompt, "\nKernel protection checks passed.\n");
    }
}
