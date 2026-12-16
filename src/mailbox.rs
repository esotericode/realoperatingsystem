//! A one-slot mailbox for asking a CPU to run a job. One sender at a time
//! posts a job, rings the CPU's doorbell and waits for the result. The
//! CPU that owns the mailbox takes the job, runs it and finishes it. The
//! job is a plain word, such as a function's address, so the box needs
//! no lock and no allocation.
//!
//! Tickets count jobs. The sender publishes the job with the ticket and
//! the owner publishes the result with it, so each side reads the other's
//! data only after seeing the ticket that covers it.
use core::sync::atomic::{
    AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};

pub struct Mailbox {
    posted: AtomicU64,
    finished: AtomicU64,
    job: AtomicUsize,
    result: AtomicU64,
}

impl Mailbox {
    pub const fn new() -> Self {
        Self {
            posted: AtomicU64::new(0),
            finished: AtomicU64::new(0),
            job: AtomicUsize::new(0),
            result: AtomicU64::new(0),
        }
    }

    /// Post `job` and return its ticket, or `None` while the previous
    /// job is unfinished. Callers must not post concurrently.
    pub fn post(&self, job: usize) -> Option<u64> {
        let ticket = self.posted.load(Relaxed);
        if self.finished.load(Acquire) != ticket {
            return None;
        }
        self.job.store(job, Relaxed);
        self.posted.store(ticket + 1, Release);
        Some(ticket + 1)
    }

    /// For the owner: the posted job and its ticket, if one is waiting.
    pub fn take(&self) -> Option<(u64, usize)> {
        let ticket = self.posted.load(Acquire);
        (ticket != self.finished.load(Relaxed)).then(|| (ticket, self.job.load(Relaxed)))
    }

    /// For the owner: publish the result of the job with this ticket.
    pub fn finish(&self, ticket: u64, result: u64) {
        self.result.store(result, Relaxed);
        self.finished.store(ticket, Release);
    }

    /// For the sender: the result of its job, once finished.
    pub fn result(&self, ticket: u64) -> Option<u64> {
        (self.finished.load(Acquire) == ticket).then(|| self.result.load(Relaxed))
    }

    /// Whether a posted job is still unfinished.
    pub fn busy(&self) -> bool {
        self.posted.load(Relaxed) != self.finished.load(Acquire)
    }

    /// How many jobs the owner has finished.
    pub fn finished(&self) -> u64 {
        self.finished.load(Acquire)
    }
}

impl Default for Mailbox {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::wait::Doorbell;
    use std::{
        sync::atomic::AtomicBool,
        thread,
        time::{Duration, Instant},
    };

    #[test]
    fn one_job_at_a_time() {
        let mailbox = Mailbox::new();
        assert_eq!(mailbox.take(), None);
        let ticket = mailbox.post(7).unwrap();
        assert!(mailbox.busy());
        assert_eq!(mailbox.post(8), None, "posted over an unfinished job");
        assert_eq!(mailbox.result(ticket), None);
        assert_eq!(mailbox.take(), Some((ticket, 7)));
        mailbox.finish(ticket, 49);
        assert_eq!(mailbox.take(), None);
        assert_eq!(mailbox.result(ticket), Some(49));
        assert!(!mailbox.busy());
        assert_eq!(mailbox.finished(), 1);
        let next = mailbox.post(8).unwrap();
        assert_eq!(mailbox.take(), Some((next, 8)));
        mailbox.finish(next, 64);
        assert_eq!(mailbox.result(next), Some(64));
        assert_eq!(mailbox.result(ticket), None, "an old ticket's result");
    }

    // The owner sleeps on its doorbell, as an idle CPU halts, and the
    // sender rings after each post. Every job runs once, in order, with
    // its own result, and the owner is never left asleep with work.
    #[test]
    fn every_job_reaches_a_sleeping_owner_and_returns_its_result() {
        const LOST: Duration = Duration::from_secs(5);
        let (mailbox, doorbell, done) = (Mailbox::new(), Doorbell::new(), AtomicBool::new(false));
        thread::scope(|s| {
            let owner = s.spawn(|| {
                let mut ran = 0u64;
                while !done.load(Acquire) {
                    doorbell.listen(1);
                    if let Some((ticket, job)) = mailbox.take() {
                        doorbell.quiet();
                        ran += 1;
                        assert_eq!(ticket, ran, "a job was skipped or repeated");
                        mailbox.finish(ticket, job as u64 * 3);
                    } else {
                        thread::park_timeout(LOST);
                    }
                }
                ran
            });
            for job in 1..=20_000usize {
                let ticket = mailbox.post(job).expect("previous job unfinished");
                if doorbell.ring().is_some() {
                    owner.thread().unpark();
                }
                let limit = Instant::now() + LOST;
                let result = loop {
                    if let Some(result) = mailbox.result(ticket) {
                        break result;
                    }
                    assert!(Instant::now() < limit, "job {job} never finished");
                    core::hint::spin_loop();
                };
                assert_eq!(result, job as u64 * 3);
            }
            done.store(true, Release);
            owner.thread().unpark();
            assert_eq!(owner.join().unwrap(), 20_000);
        });
    }
}
