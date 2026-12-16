//! Locks for kernel state that more than one CPU or thread may reach.
//! docs/DESIGN.md#sharing lists the shared state, its owners and locks.
//!
//! Lock order: the serial lock may be held while the heap lock is taken,
//! because formatting a record may allocate. The heap, CMOS, PCI
//! configuration and run queue locks are leaves. Nothing is locked while
//! one is held. Interrupt handlers take only the run queues, which are
//! IrqLocks. No holder waits for input.
//!
//! Holding any lock keeps the running thread on its CPU: a thread switch
//! requested meanwhile happens when the last lock is released. A holder
//! that tries to block panics, so it never waits for another thread on
//! its CPU.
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
    fn id() -> u32 {
        crate::cpus::number()
    }
    fn disable_preemption() {
        crate::cpus::disable_preemption();
    }
    fn enable_preemption() {
        if crate::cpus::enable_preemption() {
            crate::threads::preempt_point();
        }
    }
}

/// A lock for state no interrupt handler touches.
pub type Lock<T> = realos::lock::Lock<T, Local>;

/// A lock for state interrupt handlers also reach. Interrupts stay
/// masked on this CPU while it is held.
pub type IrqLock<T> = realos::lock::IrqLock<T, Local>;
