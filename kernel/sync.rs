//! Locks for kernel state that more than one CPU or thread may reach.
//! docs/DESIGN.md#sharing lists the shared state, its owners and locks.
//!
//! Lock order: the serial lock may be held while the heap lock is taken,
//! because formatting a record may allocate. The heap, CMOS and PCI
//! configuration locks are leaves. Nothing is locked while one is held.
//! No interrupt handler takes any of them, and no holder waits for input.
use core::arch::asm;

/// This CPU, as the locks see it.
pub struct Local;

impl realos::lock::Cpu for Local {
    fn mask() -> bool {
        let flags: u64;
        // SAFETY: reads RFLAGS, then masks interrupts on this CPU only.
        // Without `nomem`, this is also a compiler barrier.
        unsafe { asm!("pushfq", "pop {}", "cli", out(reg) flags) }
        flags & (1 << 9) != 0
    }
    fn restore(enabled: bool) {
        if enabled {
            // SAFETY: restores the state `mask` found. A compiler barrier.
            unsafe { asm!("sti", options(nostack)) }
        }
    }
    fn others() -> bool {
        crate::processor::online() > 1
    }
}

/// A lock for state no interrupt handler touches.
pub type Lock<T> = realos::lock::Lock<T, Local>;
