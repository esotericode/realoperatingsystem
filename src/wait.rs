//! Waiting on one CPU for an event or a deadline without losing a wakeup.
//! The kernel supplies the primitives. With interrupts masked, the wait
//! checks the event queue and the clock and arms a timer. One step then
//! unmasks interrupts and halts. See docs/DESIGN.md#waiting.
//!
//! A timer interrupt only wakes the CPU. The clock decides whether the
//! deadline has passed, so an early, late or stale timer interrupt cannot
//! end a wait at the wrong time.
//!
//! Masking interrupts only holds off producers on the waiting CPU. A
//! `Doorbell` covers producers on other CPUs.
use crate::clock::Instant;
use core::sync::atomic::{
    AtomicU32,
    Ordering::{Relaxed, SeqCst},
    fence,
};

/// What a wait needs from the processor and its devices. Interrupts are
/// masked during every call except while `halt` runs. On one CPU that
/// makes the queue check and the decision to halt a single step.
pub trait Idle {
    type Event;
    /// Remove the oldest event an interrupt handler queued.
    fn take(&mut self) -> Option<Self::Event>;
    /// Read the monotonic clock.
    fn now(&mut self) -> Instant;
    /// Request an interrupt at `deadline` or later. `now` was read just
    /// before. A timer that cannot reach the deadline may fire early,
    /// and the wait then arms it again.
    fn arm(&mut self, deadline: Instant, now: Instant);
    /// Withdraw the request. An interrupt it already raised may still be
    /// delivered and must be harmless.
    fn disarm(&mut self);
    /// Unmask interrupts and halt until one has been handled, as one
    /// step, then mask them again.
    fn halt(&mut self);
}

/// The next event, or `None` once the clock reaches `deadline`. Without
/// a deadline only an event ends the wait, and no timer is armed. An
/// event that is already queued wins over an expired deadline.
pub fn next<I: Idle>(cpu: &mut I, deadline: Option<Instant>) -> Option<I::Event> {
    let mut armed = false;
    let outcome = loop {
        if let Some(event) = cpu.take() {
            break Some(event);
        }
        if let Some(deadline) = deadline {
            let now = cpu.now();
            if now >= deadline {
                break None;
            }
            cpu.arm(deadline, now);
            armed = true;
            // Arming takes time. Whatever the timer does with a deadline
            // that passed meanwhile, don't halt for it.
            if cpu.now() >= deadline {
                break None;
            }
        }
        cpu.halt();
    };
    if armed {
        cpu.disarm();
    }
    outcome
}

/// Lets a CPU halt until another CPU publishes an event, with no lock
/// between them. The waiter announces itself before its last check for
/// an event, and the producer looks for a waiter after publishing. A
/// fence orders each side's two steps, so at least one side sees the
/// other. Either the check finds the event, or the producer finds the
/// waiter and interrupts it. With interrupts masked from the check to the
/// halt, that interrupt ends the halt even if it arrives first.
pub struct Doorbell(AtomicU32);

const NOBODY: u32 = u32::MAX;

impl Doorbell {
    pub const fn new() -> Self {
        Self(AtomicU32::new(NOBODY))
    }

    /// Announce that `cpu` may halt. Check for events afterwards, and
    /// halt only if there are none.
    pub fn listen(&self, cpu: u32) {
        self.0.store(cpu, Relaxed);
        fence(SeqCst);
    }

    /// Withdraw the announcement after finding an event or waking up. An
    /// interrupt already on its way arrives later and only wakes the CPU.
    pub fn quiet(&self) {
        self.0.store(NOBODY, Relaxed);
    }

    /// Whether a CPU has announced that it may halt, for reports.
    pub fn listening(&self) -> bool {
        self.0.load(Relaxed) != NOBODY
    }

    /// Call after publishing an event. Returns the CPU to interrupt, if
    /// one may be halted.
    pub fn ring(&self) -> Option<u32> {
        fence(SeqCst);
        let cpu = self.0.swap(NOBODY, Relaxed);
        (cpu != NOBODY).then_some(cpu)
    }
}

impl Default for Doorbell {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{collections::VecDeque, vec::Vec};

    #[derive(Clone, Copy, PartialEq)]
    enum Timer {
        /// Fires at the deadline, early by the given nanoseconds.
        Deadline(u64),
        /// Counts down the remaining time from the moment it is armed,
        /// early by the given nanoseconds, for at most `reach`.
        OneShot { early: u64, reach: u64 },
        /// Ticks at multiples of the period and ignores arming.
        Periodic(u64),
    }

    /// One CPU, a keyboard and a timer. Every call except `halt` takes
    /// `step` nanoseconds with interrupts masked. An interrupt raised
    /// while masked waits until the next unmask.
    struct Sim {
        time: u64,
        step: u64,
        masked: bool,
        kind: Timer,
        /// Key presses and handler-only interrupts still to come.
        keys: VecDeque<(u64, u8)>,
        noise: VecDeque<u64>,
        /// Raised but not yet handled.
        raised_keys: VecDeque<u8>,
        raised_other: bool,
        queue: VecDeque<u8>,
        timer: Option<u64>,
        last_now: Option<u64>,
        arms: u32,
        halts: u32,
        timer_interrupts: u32,
    }

    impl Sim {
        fn new(kind: Timer, step: u64) -> Self {
            Sim {
                time: 0,
                step,
                masked: true,
                kind,
                keys: VecDeque::new(),
                noise: VecDeque::new(),
                raised_keys: VecDeque::new(),
                raised_other: false,
                queue: VecDeque::new(),
                timer: None,
                last_now: None,
                arms: 0,
                halts: 0,
                timer_interrupts: 0,
            }
        }

        fn key(mut self, at: u64, byte: u8) -> Self {
            self.keys.push_back((at, byte));
            self
        }

        fn noise(mut self, at: u64) -> Self {
            self.noise.push_back(at);
            self
        }

        fn tick_due(&self, from: u64, to: u64) -> bool {
            match self.kind {
                Timer::Periodic(p) => to / p > from / p,
                _ => self.timer.is_some_and(|t| t <= to),
            }
        }

        /// Move the clock forward and raise whatever became due.
        fn advance(&mut self, to: u64) {
            let from = self.time;
            self.time = to;
            while self.keys.front().is_some_and(|&(at, _)| at <= to) {
                let (_, byte) = self.keys.pop_front().unwrap();
                self.raised_keys.push_back(byte);
            }
            while self.noise.front().is_some_and(|&at| at <= to) {
                self.noise.pop_front();
                self.raised_other = true;
            }
            if self.tick_due(from, to) {
                if !matches!(self.kind, Timer::Periodic(_)) {
                    self.timer = None;
                }
                self.raised_other = true;
                self.timer_interrupts += 1;
            }
        }

        fn masked_step(&mut self) {
            assert!(self.masked, "called with interrupts enabled");
            self.advance(self.time + self.step);
        }

        fn pending(&self) -> bool {
            !self.raised_keys.is_empty() || self.raised_other
        }

        /// Run the handlers of everything raised.
        fn deliver(&mut self) {
            self.queue.extend(self.raised_keys.drain(..));
            self.raised_other = false;
        }

        fn next_raise(&self) -> Option<u64> {
            let timer = match self.kind {
                Timer::Periodic(p) => Some((self.time / p + 1) * p),
                _ => self.timer,
            };
            [
                self.keys.front().map(|k| k.0),
                self.noise.front().copied(),
                timer,
            ]
            .into_iter()
            .flatten()
            .min()
        }

        /// The caller's unmask after a wait returns, then a pause.
        fn unmask_for(&mut self, pause: u64) {
            self.masked = false;
            let end = self.time + pause;
            loop {
                self.deliver();
                match self.next_raise() {
                    Some(t) if t <= end => self.advance(t.max(self.time)),
                    _ => break,
                }
            }
            self.advance(end.max(self.time));
            self.deliver();
            self.masked = true;
        }

        fn wait(&mut self, deadline: Option<u64>) -> Option<u8> {
            assert!(self.masked);
            self.last_now = None;
            let result = next(self, deadline.map(Instant::from_nanos));
            assert!(self.masked, "wait returned with interrupts enabled");
            if let Some(d) = deadline {
                if result.is_none() {
                    assert!(self.last_now.unwrap() >= d, "deadline ended early");
                }
            } else {
                assert!(result.is_some(), "a wait without a deadline timed out");
            }
            if !matches!(self.kind, Timer::Periodic(_)) {
                assert_eq!(self.timer, None, "timer left armed after the wait");
            }
            result
        }
    }

    impl Idle for Sim {
        type Event = u8;
        fn take(&mut self) -> Option<u8> {
            self.masked_step();
            self.queue.pop_front()
        }
        fn now(&mut self) -> Instant {
            self.masked_step();
            self.last_now = Some(self.time);
            Instant::from_nanos(self.time)
        }
        fn arm(&mut self, deadline: Instant, now: Instant) {
            self.masked_step();
            self.arms += 1;
            let (d, now) = (deadline.nanos(), now.nanos());
            assert!(now < d, "armed for a deadline already passed");
            let fire = match self.kind {
                Timer::Deadline(early) => d.saturating_sub(early),
                Timer::OneShot { early, reach } => {
                    self.time + (d - now).saturating_sub(early).min(reach)
                }
                Timer::Periodic(_) => return,
            };
            self.timer = Some(fire);
            // A deadline already behind the counter fires at once.
            if fire <= self.time {
                self.advance(self.time);
            }
        }
        fn disarm(&mut self) {
            self.masked_step();
            self.timer = None;
        }
        fn halt(&mut self) {
            assert!(self.masked);
            self.halts += 1;
            self.masked = false;
            if !self.pending() {
                let t = self
                    .next_raise()
                    .expect("halted with no interrupt coming: a lost wakeup");
                self.advance(t.max(self.time));
            }
            self.deliver();
            self.masked = true;
        }
    }

    const KINDS: [Timer; 5] = [
        Timer::Deadline(0),
        Timer::OneShot {
            early: 0,
            reach: u64::MAX,
        },
        Timer::OneShot {
            early: 7,
            reach: u64::MAX,
        },
        Timer::OneShot {
            early: 0,
            reach: 13,
        },
        Timer::Periodic(10),
    ];

    #[test]
    fn a_queued_event_returns_without_arming_or_halting() {
        for kind in KINDS {
            let mut s = Sim::new(kind, 1).key(0, 0x1e);
            s.unmask_for(0);
            assert_eq!(s.wait(Some(1000)), Some(0x1e));
            assert_eq!((s.arms, s.halts), (0, 0));
            // A queued event also wins over an expired deadline.
            let mut s = Sim::new(kind, 1).key(0, 0x1e);
            s.unmask_for(5);
            assert_eq!(s.wait(Some(0)), Some(0x1e));
        }
    }

    #[test]
    fn an_expired_deadline_returns_without_arming_or_halting() {
        for kind in KINDS {
            for deadline in [0, 1] {
                let mut s = Sim::new(kind, 1);
                assert_eq!(s.wait(Some(deadline)), None);
                assert_eq!((s.arms, s.halts), (0, 0));
            }
        }
    }

    #[test]
    fn waits_without_a_deadline_never_arm() {
        for kind in KINDS {
            let mut s = Sim::new(kind, 1).key(500, 0x2a);
            assert_eq!(s.wait(None), Some(0x2a));
            assert_eq!(s.arms, 0);
            assert!(s.time >= 500);
            if !matches!(kind, Timer::Periodic(_)) {
                // Nothing but the key woke the CPU.
                assert_eq!((s.halts, s.timer_interrupts), (1, 0));
            }
        }
    }

    #[test]
    fn a_key_arriving_at_any_moment_is_returned_once_and_promptly() {
        // Sweep the key across every masked step and the halt of several
        // iterations, with deadlines before, at and after it.
        for kind in KINDS {
            for deadline in 0..60 {
                for arrival in 0..80 {
                    let mut s = Sim::new(kind, 1).key(arrival, 0x1e);
                    let first = s.wait(Some(deadline));
                    let returned = s.time;
                    // Promptness: no oversleeping past whichever came first,
                    // allowing a few masked steps and one periodic tick.
                    let slack = 6 + match kind {
                        Timer::Periodic(p) => p,
                        _ => 0,
                    };
                    match first {
                        Some(byte) => {
                            assert_eq!(byte, 0x1e);
                            assert!(returned >= arrival);
                            assert!(returned <= arrival + slack, "{deadline} {arrival}");
                        }
                        None => {
                            assert!(returned <= deadline.max(1) + slack, "{deadline} {arrival}");
                            // Not lost: the next wait gets it.
                            s.unmask_for(0);
                            assert_eq!(s.wait(None), Some(0x1e), "{deadline} {arrival}");
                        }
                    }
                    // Exactly once.
                    s.unmask_for(200);
                    assert!(s.queue.is_empty() && s.raised_keys.is_empty());
                }
            }
        }
    }

    #[test]
    fn early_or_short_timers_are_rearmed_until_the_deadline() {
        for kind in [
            Timer::OneShot {
                early: 7,
                reach: u64::MAX,
            },
            Timer::OneShot {
                early: 0,
                reach: 13,
            },
            Timer::Deadline(5),
        ] {
            let mut s = Sim::new(kind, 1);
            assert_eq!(s.wait(Some(100)), None);
            assert!(s.time >= 100 && s.time <= 110, "{}", s.time);
            assert!(s.arms >= 2, "never rearmed");
        }
        // An accurate timer needs one arm and one halt per deadline.
        for kind in [
            Timer::Deadline(0),
            Timer::OneShot {
                early: 0,
                reach: u64::MAX,
            },
        ] {
            let mut s = Sim::new(kind, 1);
            assert_eq!(s.wait(Some(100)), None);
            assert_eq!((s.arms, s.halts, s.timer_interrupts), (1, 1, 1));
        }
    }

    #[test]
    fn unrelated_wakes_do_not_end_a_wait() {
        for kind in KINDS {
            // Noise before the key and before the deadline.
            let mut s = Sim::new(kind, 1).noise(5).noise(30).key(50, 0x10);
            assert_eq!(s.wait(None), Some(0x10));
            let mut s = Sim::new(kind, 1).noise(5).noise(30);
            assert_eq!(s.wait(Some(100)), None);
            assert!(s.time >= 100);
        }
    }

    #[test]
    fn a_cancelled_timer_leaves_at_most_one_harmless_interrupt() {
        // The key arrives just before the deadline. The timer can fire
        // between taking the key and disarming. Its interrupt arrives
        // after the wait and only wakes the CPU.
        for kind in [
            Timer::Deadline(0),
            Timer::OneShot {
                early: 0,
                reach: u64::MAX,
            },
        ] {
            let mut stale = 0;
            for arrival in 30..50 {
                let mut s = Sim::new(kind, 1).key(arrival, 0x1e).key(500, 0x9e);
                let first = s.wait(Some(40));
                let before = s.timer_interrupts;
                s.unmask_for(100);
                // Nothing fires after the wait returned.
                assert_eq!(s.timer_interrupts, before);
                if first == Some(0x1e) && before == 1 {
                    stale += 1;
                }
                // The next key wait is not cut short.
                let mut keys = Vec::new();
                while keys.len() < 2 - usize::from(first.is_some()) {
                    keys.push(s.wait(None).unwrap());
                }
                assert_eq!(keys.last(), Some(&0x9e));
                assert!(s.time >= 500);
            }
            assert!(stale > 0, "the sweep never raced the timer");
        }
    }
}

#[cfg(test)]
mod doorbell {
    extern crate std;
    use super::*;
    use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::*};
    use std::{
        thread,
        time::{Duration, Instant},
    };

    #[derive(Clone, Copy)]
    enum Step {
        Listen,
        Check,
        Halt,
    }

    /// CPU 1 runs `order` until it finds an event. CPU 0 publishes one
    /// and rings. A halted CPU stays halted until an interrupt is pending,
    /// and a pending interrupt ends the next halt at once. `schedule`
    /// picks which CPU moves at each turn. Returns whether CPU 1 found the
    /// event and whether the doorbell had to wake it.
    fn run(order: [Step; 3], schedule: u32) -> (bool, bool) {
        let bell = Doorbell::new();
        let event = AtomicBool::new(false);
        let (mut pc, mut produced, mut pending, mut halted, mut woken) =
            (0, 0, false, false, false);
        for turn in 0..32 {
            let consumer = !halted || pending;
            let producer = produced < 2;
            if !consumer && !producer {
                return (false, woken);
            }
            if consumer && (!producer || schedule >> turn & 1 == 1) {
                if halted {
                    (halted, pending, woken, pc) = (false, false, true, 0);
                    continue;
                }
                match order[pc] {
                    Step::Listen => bell.listen(1),
                    Step::Check if event.load(Acquire) => {
                        bell.quiet();
                        return (true, woken);
                    }
                    Step::Check => {}
                    Step::Halt if pending => (pending, pc) = (false, usize::MAX),
                    Step::Halt => halted = true,
                }
                pc = pc.wrapping_add(1) % 3;
            } else {
                if produced == 0 {
                    event.store(true, Release);
                } else if let Some(cpu) = bell.ring() {
                    assert_eq!(cpu, 1);
                    pending = true;
                }
                produced += 1;
            }
        }
        unreachable!("the model did not settle");
    }

    #[test]
    fn every_interleaving_delivers_the_event() {
        let (mut woken, mut found) = (0, 0);
        for schedule in 0..1 << 16 {
            let (got, rang) = run([Step::Listen, Step::Check, Step::Halt], schedule);
            assert!(got, "schedule {schedule:#b} slept through the event");
            if rang { woken += 1 } else { found += 1 }
        }
        assert!(woken > 0 && found > 0, "{woken} woken, {found} found");
        // Checking before announcing loses the wakeup in some interleaving.
        let lost = (0..1 << 16).filter(|&s| !run([Step::Check, Step::Listen, Step::Halt], s).0);
        assert!(lost.count() > 0);
    }

    // Two threads stand in for CPUs. Parking is the halt and unparking
    // the interrupt: an unpark before the park ends it at once, as a
    // pending interrupt ends `sti; hlt`.
    #[test]
    fn a_producer_on_another_cpu_never_leaves_the_waiter_halted() {
        const EVENTS: usize = 20_000;
        // Far beyond any scheduling delay. Only a lost wakeup waits this long.
        const LOST: Duration = Duration::from_secs(5);
        let bell = Doorbell::new();
        let published = AtomicUsize::new(0);
        let (longest, halts) = thread::scope(|s| {
            let waiter = s.spawn(|| {
                let (mut taken, mut longest, mut halts) = (0, Duration::ZERO, 0);
                while taken < EVENTS {
                    bell.listen(1);
                    let ready = published.load(Acquire);
                    if ready > taken {
                        bell.quiet();
                        taken = ready;
                        continue;
                    }
                    let start = Instant::now();
                    thread::park_timeout(LOST);
                    longest = longest.max(start.elapsed());
                    halts += 1;
                    bell.quiet();
                }
                (longest, halts)
            });
            for i in 1..=EVENTS {
                published.store(i, Release);
                if let Some(cpu) = bell.ring() {
                    assert_eq!(cpu, 1);
                    waiter.thread().unpark();
                }
                if i % 256 == 0 {
                    thread::sleep(Duration::from_micros(200));
                }
            }
            waiter.join().unwrap()
        });
        assert!(halts > 0, "the waiter never halted");
        assert!(longest < LOST, "a wakeup was lost");
    }
}
