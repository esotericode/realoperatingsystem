//! Stopping every CPU for a crash report. The first CPU to fail becomes
//! the reporter. It interrupts every other CPU running kernel code and
//! waits a bounded time for each to stop, so a second failure cannot
//! interleave its report. A CPU that fails later, or receives the
//! interrupt, records that it stopped and halts. Only atomics are used:
//! the reporter takes no locks, because a stopped CPU may hold one, and
//! never allocates.
//!
//! Each CPU has a `Member`. A CPU joins before it runs kernel code that
//! another CPU could need to stop. Joining and the election form a pair
//! of sequentially consistent stores and loads, so a CPU that joins while
//! a report begins either is seen and interrupted by the reporter or sees
//! the request and stops itself.
use core::sync::atomic::{
    AtomicBool,
    Ordering::{Acquire, Release, SeqCst},
};

pub struct Stop {
    reporting: AtomicBool,
}

/// One CPU's part in a stop.
pub struct Member {
    online: AtomicBool,
    stopped: AtomicBool,
}

impl Member {
    pub const fn new() -> Self {
        Self {
            online: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
        }
    }

    /// Start running kernel code. Returns false if a reporter has already
    /// asked every CPU to stop. Then call `stop` and halt instead.
    pub fn join(&self, stop: &Stop) -> bool {
        self.online.store(true, SeqCst);
        !stop.reporting.load(SeqCst)
    }

    /// Record that this CPU will run nothing more, then halt. A CPU may
    /// get here twice, for example by a failure and then by the reporter's
    /// interrupt. It still counts once.
    pub fn stop(&self) {
        self.stopped.store(true, Release);
    }

    /// Whether this CPU has joined.
    pub fn online(&self) -> bool {
        self.online.load(Acquire)
    }

    /// Whether this CPU has stopped.
    pub fn stopped(&self) -> bool {
        self.stopped.load(Acquire)
    }
}

impl Default for Member {
    fn default() -> Self {
        Self::new()
    }
}

impl Stop {
    pub const fn new() -> Self {
        Self {
            reporting: AtomicBool::new(false),
        }
    }

    /// Whether this CPU reports. True for exactly one caller. Mask
    /// interrupts first. Every other caller must stop and halt.
    pub fn elect(&self) -> bool {
        !self.reporting.swap(true, SeqCst)
    }

    /// Whether a reporter has asked the other CPUs to stop.
    pub fn requested(&self) -> bool {
        self.reporting.load(Acquire)
    }

    /// For the reporter, after the election: `interrupt` each of `others`
    /// whose member has joined, then wait until each has stopped or
    /// `waiting` returns false. Returns how many did not stop.
    pub fn stop_others<'a, C: 'a>(
        &self,
        others: impl Iterator<Item = &'a C> + Clone,
        member: impl Fn(&C) -> &Member,
        mut interrupt: impl FnMut(&C),
        mut waiting: impl FnMut() -> bool,
    ) -> usize {
        // A CPU that joins after this pass sees the request and stops
        // itself. The wait below still counts it until it does.
        for cpu in others.clone() {
            if member(cpu).online.load(SeqCst) {
                interrupt(cpu);
            }
        }
        // Report the count that ended the wait. A CPU that joins after it
        // stops itself, and counting it again would report it as missing.
        loop {
            let missing = others
                .clone()
                .map(&member)
                .filter(|m| m.online.load(SeqCst) && !m.stopped())
                .count();
            if missing == 0 || !waiting() {
                return missing;
            }
            core::hint::spin_loop();
        }
    }
}

impl Default for Stop {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{
        boxed::Box,
        sync::{Barrier, atomic::AtomicUsize, mpsc},
        thread,
        time::{Duration, Instant},
        vec::Vec,
    };

    // Far beyond any scheduling delay. Only a stuck reporter takes this long.
    const STUCK: Duration = Duration::from_secs(5);

    /// Run a reporter on its own thread and fail if it never finishes.
    fn reporter<T: Send + 'static>(report: impl FnOnce() -> T + Send + 'static) -> T {
        let (done, result) = mpsc::channel();
        thread::spawn(move || done.send(report()));
        result
            .recv_timeout(STUCK)
            .expect("the reporter never finished")
    }

    /// A simulated CPU. `interrupted` stands in for the reporter's NMI.
    #[derive(Default)]
    struct Cpu {
        member: Member,
        interrupted: AtomicBool,
        deaf: bool,
    }

    fn leak<T>(value: T) -> &'static T {
        Box::leak(Box::new(value))
    }

    fn joined(n: usize, stop: &Stop) -> &'static [Cpu] {
        let cpus: Vec<Cpu> = (0..n).map(|_| Cpu::default()).collect();
        let cpus = Box::leak(cpus.into_boxed_slice());
        assert!(cpus.iter().all(|c| c.member.join(stop)));
        cpus
    }

    /// Stop every CPU but `me`, waiting until `limit`.
    fn stop_others(stop: &Stop, cpus: &[Cpu], me: usize, limit: Instant) -> usize {
        stop.stop_others(
            cpus.iter()
                .enumerate()
                .filter(move |(i, _)| *i != me)
                .map(|(_, c)| c),
            |c| &c.member,
            |c| c.interrupted.store(true, Release),
            || Instant::now() < limit,
        )
    }

    /// Run until interrupted, then stop, unless deaf.
    fn run(cpu: &Cpu) {
        let limit = Instant::now() + STUCK;
        while !cpu.interrupted.load(Acquire) {
            assert!(Instant::now() < limit, "never interrupted");
            core::hint::spin_loop();
        }
        if !cpu.deaf {
            cpu.member.stop();
        }
    }

    #[test]
    fn simultaneous_failures_elect_one_reporter() {
        for _ in 0..200 {
            let stop = leak(Stop::new());
            let cpus = joined(8, stop);
            let start = leak(Barrier::new(8));
            let failures: Vec<_> = (0..8)
                .map(|me| {
                    thread::spawn(move || {
                        start.wait();
                        if stop.elect() {
                            assert!(stop.requested());
                            Some(stop_others(stop, cpus, me, Instant::now() + STUCK))
                        } else {
                            cpus[me].member.stop();
                            None
                        }
                    })
                })
                .collect();
            let missing: Vec<usize> = reporter(move || {
                failures
                    .into_iter()
                    .filter_map(|f| f.join().unwrap())
                    .collect()
            });
            assert_eq!(missing, [0], "one reporter, and every other CPU stopped");
        }
    }

    #[test]
    fn interrupted_cpus_stop_and_one_that_never_does_is_reported() {
        let stop = leak(Stop::new());
        let mut cpus: Vec<Cpu> = (0..4).map(|_| Cpu::default()).collect();
        // The last holds out, for example spinning inside an NMI handler.
        cpus[3].deaf = true;
        let cpus: &'static [Cpu] = Box::leak(cpus.into_boxed_slice());
        assert!(cpus.iter().all(|c| c.member.join(stop)));
        let running: Vec<_> = (1..4)
            .map(|i| thread::spawn(move || run(&cpus[i])))
            .collect();
        assert!(!stop.requested());
        assert!(stop.elect());
        let limit = Instant::now() + Duration::from_millis(50);
        assert_eq!(reporter(move || stop_others(stop, cpus, 0, limit)), 1);
        assert!(Instant::now() >= limit);
        running.into_iter().for_each(|r| r.join().unwrap());
        assert!(cpus[1..].iter().all(|c| c.interrupted.load(Acquire)));
        assert!(!stop.elect(), "a later failure must not report");
    }

    #[test]
    fn stopping_twice_counts_once() {
        let stop = leak(Stop::new());
        let cpus = joined(3, stop);
        assert!(stop.elect());
        // One CPU fails, then the reporter's interrupt stops it again. The
        // other never stops, and the reporter must still wait for it.
        cpus[1].member.stop();
        cpus[1].member.stop();
        let limit = Instant::now() + Duration::from_millis(20);
        assert_eq!(reporter(move || stop_others(stop, cpus, 0, limit)), 1);
    }

    #[test]
    fn a_cpu_that_joins_during_a_report_stops() {
        for _ in 0..500 {
            let stop = leak(Stop::new());
            let cpus = joined(1, stop);
            let late: &'static [Cpu] = Box::leak((0..3).map(|_| Cpu::default()).collect());
            let all: &'static [&Cpu] = Box::leak(
                core::iter::once(&cpus[0])
                    .chain(late)
                    .collect::<Vec<_>>()
                    .into_boxed_slice(),
            );
            let start = leak(Barrier::new(4));
            let stopped_itself = leak(AtomicUsize::new(0));
            let joining: Vec<_> = late
                .iter()
                .map(|cpu| {
                    thread::spawn(move || {
                        start.wait();
                        if cpu.member.join(stop) {
                            run(cpu);
                        } else {
                            cpu.member.stop();
                            stopped_itself.fetch_add(1, Release);
                        }
                    })
                })
                .collect();
            let missing = reporter(move || {
                start.wait();
                assert!(stop.elect());
                let limit = Instant::now() + STUCK;
                stop.stop_others(
                    all[1..].iter().copied(),
                    |c| &c.member,
                    |c| c.interrupted.store(true, Release),
                    || Instant::now() < limit,
                )
            });
            assert_eq!(missing, 0);
            joining.into_iter().for_each(|j| j.join().unwrap());
            assert!(late.iter().all(|c| c.member.stopped()));
        }
    }

    #[test]
    fn without_peers_the_reporter_never_waits() {
        let stop = leak(Stop::new());
        let cpus = joined(1, stop);
        assert!(stop.elect());
        let never = Instant::now() - Duration::from_secs(1);
        assert_eq!(stop_others(stop, cpus, 0, never), 0);
        // CPUs that never joined run no kernel code, so none is waited for.
        let parked: &'static [Cpu] = Box::leak((0..3).map(|_| Cpu::default()).collect());
        assert_eq!(stop_others(stop, parked, usize::MAX, never), 0);
        assert!(parked.iter().all(|c| !c.interrupted.load(Acquire)));
        // Without a clock to bound the wait, report the others at once.
        let others = joined(3, leak(Stop::new()));
        assert_eq!(reporter(move || stop_others(stop, others, 0, never)), 2);
    }
}
