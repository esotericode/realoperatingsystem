//! Spinlocks for state that more than one CPU or thread can reach. A lock
//! owns one value and lends it through a guard that releases the lock when
//! dropped. See docs/DESIGN.md#sharing for what each kernel lock protects
//! and the order in which locks may be taken.
//!
//! `Lock` leaves interrupts alone. Use it for state no interrupt handler
//! touches. `IrqLock` masks this CPU's interrupts before it takes the lock
//! and restores them after release, so a handler on the same CPU waits
//! until the holder is done. A holder must never sleep.
//!
//! A lock records the CPU that holds it. A CPU that finds itself holding
//! the lock it wants would spin forever: a handler interrupted the holder,
//! or the holder took the lock again. The lock panics at the caller
//! instead. Another CPU's hold is waited for.
//!
//! A holder is never switched out for another thread. Every lock disables
//! preemption before it spins and enables it again after release, so the
//! holder stays on its CPU until it is done. A thread on the same CPU
//! therefore never finds the lock held by a thread that cannot run.
use core::{
    cell::UnsafeCell,
    marker::PhantomData,
    ops::{Deref, DerefMut},
    sync::atomic::{
        AtomicU32,
        Ordering::{Acquire, Relaxed, Release},
    },
};

/// What a lock needs from the processor it runs on.
pub trait Cpu {
    /// Mask this CPU's interrupts. Returns whether they were enabled.
    fn mask() -> bool;
    /// Unmask this CPU's interrupts if `enabled`.
    fn restore(enabled: bool);
    /// This CPU's number, unique among the CPUs that can take a lock.
    /// `u32::MAX` is reserved.
    fn id() -> u32;
    /// Keep the running thread on this CPU. Called before a lock is taken
    /// and paired with `enable_preemption` after its release. Pairs nest.
    fn disable_preemption() {}
    /// Undo one `disable_preemption`. The last one may switch threads.
    fn enable_preemption() {}
}

/// Nobody holds the lock.
const FREE: u32 = u32::MAX;

/// A spinlock. `MASK` selects whether it masks local interrupts.
pub struct Spin<T, C, const MASK: bool> {
    name: &'static str,
    // FREE, or the number of the CPU that holds the lock. One atomic, so
    // a handler that interrupts the acquiring CPU sees either state whole.
    holder: AtomicU32,
    value: UnsafeCell<T>,
    cpu: PhantomData<fn() -> C>,
}

/// For state no interrupt handler touches.
pub type Lock<T, C> = Spin<T, C, false>;
/// For state an interrupt handler on the same CPU may also take.
pub type IrqLock<T, C> = Spin<T, C, true>;

// SAFETY: the holder admits one guard at a time, and the value moves to
// whichever CPU holds it, so sharing the lock needs only T: Send.
unsafe impl<T: Send, C, const MASK: bool> Sync for Spin<T, C, MASK> {}

impl<T, C: Cpu, const MASK: bool> Spin<T, C, MASK> {
    /// `name` identifies the lock in a panic.
    pub const fn new(name: &'static str, value: T) -> Self {
        Self {
            name,
            holder: AtomicU32::new(FREE),
            value: UnsafeCell::new(value),
            cpu: PhantomData,
        }
    }

    /// Wait for the lock. Panics if this CPU already holds it.
    #[track_caller]
    pub fn lock(&self) -> Guard<'_, T, C, MASK> {
        let enabled = MASK && C::mask();
        // Before spinning, so a holder on this CPU can never be switched
        // out in favor of a thread that would spin for it.
        C::disable_preemption();
        let me = C::id();
        // Cpu is a safe trait. Even a faulty implementation must never
        // exchange FREE for FREE and hand out two mutable guards.
        assert_ne!(me, FREE, "reserved lock owner");
        while let Err(holder) = self.holder.compare_exchange(FREE, me, Acquire, Relaxed) {
            assert!(holder != me, "{} lock already held on this CPU", self.name);
            while self.holder.load(Relaxed) != FREE {
                core::hint::spin_loop();
            }
        }
        Guard {
            lock: self,
            enabled,
            local: PhantomData,
        }
    }
}

/// Access to the locked value. Dropping it releases the lock.
pub struct Guard<'a, T, C: Cpu, const MASK: bool> {
    lock: &'a Spin<T, C, MASK>,
    enabled: bool,
    // Release on the CPU that locked, whose interrupt state it restores.
    local: PhantomData<*const ()>,
}

impl<T, C: Cpu, const MASK: bool> Deref for Guard<'_, T, C, MASK> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the guard holds the lock, so no other reference exists.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T, C: Cpu, const MASK: bool> DerefMut for Guard<'_, T, C, MASK> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as for deref, and the guard is borrowed mutably.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T, C: Cpu, const MASK: bool> Drop for Guard<'_, T, C, MASK> {
    fn drop(&mut self) {
        self.lock.holder.store(FREE, Release);
        if MASK {
            C::restore(self.enabled);
        }
        C::enable_preemption();
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::heap::{Arena, GRANULE, words};
    use std::{
        boxed::Box,
        cell::{Cell, RefCell},
        string::String,
        sync::{
            Barrier,
            atomic::{AtomicBool, AtomicU8, Ordering},
        },
        thread, vec,
        vec::Vec,
    };

    /// Host threads standing in for CPUs. They have no interrupts.
    struct Threads;
    static NEXT: AtomicU32 = AtomicU32::new(1);
    std::thread_local! {
        static ID: u32 = NEXT.fetch_add(1, Ordering::Relaxed);
    }
    impl Cpu for Threads {
        fn mask() -> bool {
            false
        }
        fn restore(_: bool) {}
        fn id() -> u32 {
            ID.with(|id| *id)
        }
    }

    #[test]
    #[should_panic(expected = "reserved lock owner")]
    fn reserved_cpu_number_cannot_take_a_lock() {
        struct Invalid;
        impl Cpu for Invalid {
            fn mask() -> bool {
                false
            }
            fn restore(_: bool) {}
            fn id() -> u32 {
                FREE
            }
        }
        drop(Lock::<_, Invalid>::new("test", 0).lock());
    }

    #[test]
    fn contention_never_loses_an_update() {
        fn hammer<const MASK: bool>() {
            let total: Spin<u64, Threads, MASK> = Spin::new("counter", 0);
            thread::scope(|s| {
                for _ in 0..8 {
                    s.spawn(|| {
                        for _ in 0..20_000 {
                            let mut held = total.lock();
                            // Widen the window between the read and the write.
                            let seen = *held;
                            core::hint::spin_loop();
                            *held = seen + 1;
                        }
                    });
                }
            });
            assert_eq!(*total.lock(), 160_000);
        }
        hammer::<false>();
        hammer::<true>();
    }

    // Eight CPUs share the heap's arena. Each marks the granules it was
    // given and checks that no other CPU holds any of them.
    #[test]
    fn simultaneous_allocations_never_overlap() {
        const BYTES: usize = 4096 * GRANULE;
        let mut bits = vec![0; words(BYTES)];
        let heap: Lock<Arena, Threads> = Lock::new("heap", Arena::new(&mut bits, BYTES).unwrap());
        let owner: Vec<AtomicU8> = (0..BYTES / GRANULE).map(|_| AtomicU8::new(0)).collect();
        let claim = |offset: usize, size: usize, from: u8, to: u8| {
            let granules = offset / GRANULE..(offset + size).div_ceil(GRANULE);
            for (granule, mark) in owner[granules.clone()].iter().zip(granules) {
                let swapped =
                    granule.compare_exchange(from, to, Ordering::Relaxed, Ordering::Relaxed);
                assert_eq!(swapped, Ok(from), "granule {mark} shared");
            }
        };
        thread::scope(|s| {
            for id in 1..=8u8 {
                let (heap, claim) = (&heap, &claim);
                s.spawn(move || {
                    let mut seed = 0x9e37_79b9_7f4a_7c15u64.wrapping_mul(u64::from(id));
                    let mut next = |n: u64| {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        (seed % n) as usize
                    };
                    let mut live = Vec::new();
                    for _ in 0..5_000 {
                        if live.len() < 16 && next(2) == 0 {
                            let size = 1 + next(512);
                            let align = 1 << next(7);
                            let block = heap.lock().allocate(size, align);
                            if let Some(offset) = block {
                                claim(offset, size, 0, id);
                                live.push((offset, size));
                            }
                        } else if !live.is_empty() {
                            let (offset, size) = live.swap_remove(next(live.len() as u64));
                            claim(offset, size, id, 0);
                            heap.lock().release(offset, size).unwrap();
                        }
                    }
                    for (offset, size) in live {
                        claim(offset, size, id, 0);
                        heap.lock().release(offset, size).unwrap();
                    }
                });
            }
        });
        assert_eq!(heap.lock().used(), 0);
    }

    // One simulated CPU. Interrupt handlers run with interrupts masked, at
    // once if they are enabled, or when the foreground unmasks them.
    struct Alone;
    std::thread_local! {
        static ENABLED: Cell<bool> = const { Cell::new(true) };
        static PENDING: RefCell<Vec<fn()>> = const { RefCell::new(Vec::new()) };
    }
    impl Cpu for Alone {
        fn mask() -> bool {
            ENABLED.replace(false)
        }
        fn restore(enabled: bool) {
            if enabled {
                ENABLED.set(true);
                while let Some(handler) = PENDING.with(|p| p.borrow_mut().pop()) {
                    deliver(handler);
                }
            }
        }
        fn id() -> u32 {
            0
        }
    }
    fn deliver(handler: fn()) {
        ENABLED.set(false);
        handler();
        ENABLED.set(true);
    }
    fn raise(handler: fn()) {
        if ENABLED.get() {
            deliver(handler);
        } else {
            PENDING.with(|p| p.borrow_mut().push(handler));
        }
    }

    static EVENTS: IrqLock<Vec<&str>, Alone> = IrqLock::new("events", Vec::new());

    #[test]
    fn an_interrupt_on_the_same_cpu_waits_for_the_holder() {
        fn handler() {
            EVENTS.lock().push("interrupt");
        }
        {
            let mut events = EVENTS.lock();
            assert!(!ENABLED.get(), "held with interrupts enabled");
            raise(handler);
            events.push("holder");
        }
        assert!(ENABLED.get(), "interrupts stayed masked");
        assert_eq!(*EVENTS.lock(), ["holder", "interrupt"]);
        // A holder that found interrupts masked leaves them masked.
        let outer = Alone::mask();
        drop(EVENTS.lock());
        assert!(!ENABLED.get());
        Alone::restore(outer);
    }

    static PLAIN: Lock<u32, Alone> = Lock::new("Plain", 0);

    fn panic_message(run: impl FnOnce() + std::panic::UnwindSafe) -> String {
        let payload = std::panic::catch_unwind(run).unwrap_err();
        *payload
            .downcast::<String>()
            .unwrap_or_else(|_| Box::new(String::new()))
    }

    #[test]
    fn a_lock_held_by_this_cpu_panics_instead_of_spinning() {
        fn handler() {
            *PLAIN.lock() += 1;
        }
        // A handler takes a lock its interrupted holder could never release.
        let message = panic_message(|| {
            let _held = PLAIN.lock();
            raise(handler);
        });
        assert_eq!(message, "Plain lock already held on this CPU");
        ENABLED.set(true);
        // The same holds for a holder that locks again.
        let message = panic_message(|| {
            let _held = PLAIN.lock();
            let _again = PLAIN.lock();
        });
        assert_eq!(message, "Plain lock already held on this CPU");
        // Unwinding released the lock, and an unheld lock never panics.
        raise(handler);
        assert_eq!(*PLAIN.lock(), 1);
    }

    // One simulated CPU that records what the lock asks of it.
    struct Recording;
    std::thread_local! {
        static DEPTH: Cell<u32> = const { Cell::new(0) };
        static MASKED: Cell<bool> = const { Cell::new(false) };
        static EVENTS_SEEN: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
    }
    fn note(event: &'static str) {
        EVENTS_SEEN.with(|e| e.borrow_mut().push(event));
    }
    impl Cpu for Recording {
        fn mask() -> bool {
            note("mask");
            !MASKED.replace(true)
        }
        fn restore(enabled: bool) {
            note("restore");
            if enabled {
                MASKED.set(false);
            }
        }
        fn id() -> u32 {
            0
        }
        fn disable_preemption() {
            note("disable");
            DEPTH.set(DEPTH.get() + 1);
        }
        fn enable_preemption() {
            note("enable");
            DEPTH.set(DEPTH.get().checked_sub(1).expect("unpaired enable"));
        }
    }

    #[test]
    fn a_holder_cannot_be_preempted_until_release() {
        let outer: Lock<u32, Recording> = Lock::new("outer", 0);
        let inner: IrqLock<u32, Recording> = IrqLock::new("inner", 0);
        {
            let _a = outer.lock();
            assert_eq!(DEPTH.get(), 1);
            {
                let _b = inner.lock();
                assert_eq!(DEPTH.get(), 2);
                assert!(MASKED.get());
            }
            assert_eq!(DEPTH.get(), 1);
            assert!(!MASKED.get(), "interrupts stayed masked");
        }
        assert_eq!(DEPTH.get(), 0);
        // Masking comes first and preemption returns last, so a switch at
        // release never happens with interrupts masked by the lock.
        let events = EVENTS_SEEN.with(|e| e.take());
        assert_eq!(
            events,
            ["disable", "mask", "disable", "restore", "enable", "enable"]
        );
    }

    // A lock held by another CPU is waited for, however long it is held.
    #[test]
    fn a_lock_held_by_another_cpu_is_waited_for() {
        let shared: Lock<u32, Threads> = Lock::new("Shared", 0);
        let (held, released) = (Barrier::new(2), AtomicBool::new(false));
        thread::scope(|s| {
            s.spawn(|| {
                let mut value = shared.lock();
                held.wait();
                thread::sleep(std::time::Duration::from_millis(50));
                *value = 1;
                released.store(true, Ordering::Relaxed);
            });
            held.wait();
            let mut value = shared.lock();
            assert!(released.load(Ordering::Relaxed), "taken while held");
            assert_eq!(*value, 1);
            *value = 2;
        });
        assert_eq!(*shared.lock(), 2);
    }
}
