//! Stopping every CPU for a crash report. The first CPU to fail becomes
//! the reporter. It asks the others to stop and waits a bounded time for
//! them to acknowledge, so a second failure cannot interleave its report.
//! A CPU that fails later, or receives the request, acknowledges and
//! halts. Only atomics are used: the reporter takes no locks, because a
//! stopped CPU may hold one, and never allocates.
use core::sync::atomic::{
    AtomicBool, AtomicUsize,
    Ordering::{AcqRel, Acquire, Release},
};

pub struct Stop {
    reporting: AtomicBool,
    stopped: AtomicUsize,
}

impl Stop {
    pub const fn new() -> Self {
        Self {
            reporting: AtomicBool::new(false),
            stopped: AtomicUsize::new(0),
        }
    }

    /// Whether this CPU reports. True for exactly one caller. Mask
    /// interrupts first. Every other caller must acknowledge and halt.
    pub fn elect(&self) -> bool {
        !self.reporting.swap(true, AcqRel)
    }

    /// Whether a reporter has asked the other CPUs to stop.
    pub fn requested(&self) -> bool {
        self.reporting.load(Acquire)
    }

    /// Record that this CPU will run nothing more, then halt.
    pub fn acknowledge(&self) {
        self.stopped.fetch_add(1, Release);
    }

    /// For the reporter: wait until `peers` CPUs have acknowledged or
    /// `waiting` returns false. Returns how many did not acknowledge.
    pub fn wait(&self, peers: usize, mut waiting: impl FnMut() -> bool) -> usize {
        let missing = || peers.saturating_sub(self.stopped.load(Acquire));
        while missing() > 0 {
            if !waiting() {
                break;
            }
            core::hint::spin_loop();
        }
        missing()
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
        sync::{Barrier, mpsc},
        thread,
        time::{Duration, Instant},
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

    #[test]
    fn simultaneous_failures_elect_one_reporter() {
        for _ in 0..200 {
            let stop: &'static Stop = Box::leak(Box::new(Stop::new()));
            let start: &'static Barrier = Box::leak(Box::new(Barrier::new(8)));
            let failures: [_; 8] = core::array::from_fn(|_| {
                thread::spawn(|| {
                    start.wait();
                    if stop.elect() {
                        assert!(stop.requested());
                        let limit = Instant::now() + STUCK;
                        Some(stop.wait(7, || Instant::now() < limit))
                    } else {
                        stop.acknowledge();
                        None
                    }
                })
            });
            let missing: std::vec::Vec<usize> = reporter(move || {
                failures
                    .into_iter()
                    .filter_map(|f| f.join().unwrap())
                    .collect()
            });
            assert_eq!(missing, [0], "one reporter, and every other CPU stopped");
            assert_eq!(stop.stopped.load(Acquire), 7);
        }
    }

    #[test]
    fn a_peer_that_never_stops_is_reported_after_the_bound() {
        let stop: &'static Stop = Box::leak(Box::new(Stop::new()));
        assert!(!stop.requested());
        assert!(stop.elect());
        // Two of three peers stop. The third holds out, for example with
        // interrupts masked while it spins on a lock.
        for _ in 0..2 {
            thread::spawn(|| stop.acknowledge()).join().unwrap();
        }
        let limit = Instant::now() + Duration::from_millis(50);
        assert_eq!(reporter(move || stop.wait(3, || Instant::now() < limit)), 1);
        assert!(Instant::now() >= limit);
        assert!(!stop.elect(), "a later failure must not report");
    }

    #[test]
    fn without_peers_the_reporter_never_waits() {
        let stop: &'static Stop = Box::leak(Box::new(Stop::new()));
        assert!(stop.elect());
        assert_eq!(stop.wait(0, || panic!("waited for nobody")), 0);
        // Without a clock to bound the wait, report the peers at once.
        assert_eq!(reporter(move || stop.wait(2, || false)), 2);
    }
}
