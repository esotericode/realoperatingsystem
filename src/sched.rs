//! Choosing which thread a CPU runs next. Each CPU has a `Core` for the
//! threads it owns: the one it is running, the ready threads and the
//! deadlines of threads waiting for a timer. The kernel guards each Core
//! with that CPU's lock and performs the context switch itself. See
//! docs/DESIGN.md#threads.
//!
//! Each thread accumulates virtual time, the CPU time it has used. The
//! CPU runs the ready thread with the least, so threads that stay
//! runnable share it equally, one slice at a time. A thread that wakes
//! keeps its virtual time, but never trails the others by more than half
//! a slice. It therefore runs at once after a sleep, ahead of busy
//! threads, unless it has already used more than its share. Sleeping
//! earns no credit beyond that half slice, so waking often cannot buy a
//! larger share. While a thread stays runnable, no other thread on its CPU
//! gains more than three slices of CPU time on it, plus twice the longest
//! delay in ending a slice. The tests below check that bound.
//!
//! A wakeup for a thread that has not blocked yet leaves a permit, and its
//! next block returns at once, so no wakeup is lost. The idle thread runs
//! only when nothing else is ready.
use crate::clock::Instant;
use core::time::Duration;

/// How long a thread runs before the CPU looks for a thread with less
/// virtual time. Woken threads do not wait for it, so it bounds fairness
/// between busy threads, not input latency. 10 ms matches the PIT tick of
/// the PIC path. An interim value that no measurement set: the kernel
/// passes it to `Core::start`, and nothing else depends on it.
pub const SLICE: Duration = Duration::from_millis(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Not owned by this CPU.
    Absent,
    /// Waiting for its turn.
    Ready,
    /// This CPU is running it.
    Running,
    /// Blocked until a wakeup or its deadline.
    Sleeping,
    /// Finished. Released once the CPU has switched away from it.
    Exited,
}

/// The threads one CPU owns.
pub struct Core<const N: usize> {
    state: [State; N],
    permit: [bool; N],
    deadline: [Option<Instant>; N],
    // CPU time used, in nanoseconds, raised when a thread joins or wakes
    // so that it never trails the others by more than allowed.
    vtime: [u64; N],
    // When each thread last became ready, to break ties first come first.
    order: [u64; N],
    arrivals: u64,
    // The least virtual time among runnable threads when last measured.
    // It never decreases.
    floor: u64,
    current: usize,
    idle: usize,
    // When the current thread's turn began.
    since: Instant,
    slice: u64,
}

impl<const N: usize> Core<N> {
    const _FITS: () = assert!(N > 1);

    pub const fn new() -> Self {
        let () = Self::_FITS;
        Self {
            state: [State::Absent; N],
            permit: [false; N],
            deadline: [None; N],
            vtime: [0; N],
            order: [0; N],
            arrivals: 0,
            floor: 0,
            current: 0,
            idle: 0,
            since: Instant::from_nanos(0),
            slice: 0,
        }
    }

    /// Adopt `current`, which is already running, and `idle`, which runs
    /// whenever no other thread is ready. Threads take turns of `slice`.
    pub fn start(&mut self, current: usize, idle: usize, now: Instant, slice: Duration) {
        assert!(current != idle && self.state.iter().all(|&s| s == State::Absent));
        assert!(!slice.is_zero());
        self.state[current] = State::Running;
        self.state[idle] = State::Ready;
        self.current = current;
        self.idle = idle;
        self.since = now;
        self.slice = u64::try_from(slice.as_nanos()).unwrap_or(u64::MAX);
    }

    pub fn current(&self) -> usize {
        self.current
    }

    pub fn idle(&self) -> usize {
        self.idle
    }

    pub fn state(&self, t: usize) -> State {
        self.state[t]
    }

    /// The deadline `t` armed, if any.
    pub fn deadline(&self, t: usize) -> Option<Instant> {
        self.deadline[t]
    }

    /// `t`'s virtual time in nanoseconds, including the running thread's
    /// current turn.
    pub fn vtime(&self, t: usize, now: Instant) -> u64 {
        self.vtime[t] + if t == self.current { self.used(now) } else { 0 }
    }

    /// The least virtual time among runnable threads, as last measured.
    pub fn floor(&self) -> u64 {
        self.floor
    }

    /// Ready threads in the order they would run without new wakeups.
    pub fn queue(&self) -> impl Iterator<Item = usize> {
        let mut list = [0usize; N];
        let mut len = 0;
        for t in self.ready() {
            list[len] = t;
            len += 1;
        }
        list[..len].sort_unstable_by_key(|&t| (self.vtime[t], self.order[t]));
        list.into_iter().take(len)
    }

    // Ready threads other than the idle thread.
    fn ready(&self) -> impl Iterator<Item = usize> + '_ {
        (0..N).filter(|&t| t != self.idle && self.state[t] == State::Ready)
    }

    // CPU time of the current turn, not yet added to its virtual time.
    fn used(&self, now: Instant) -> u64 {
        if self.current == self.idle {
            return 0;
        }
        u64::try_from(now.saturating_since(self.since).as_nanos()).unwrap_or(u64::MAX)
    }

    // Raise the floor to the least virtual time of the runnable threads,
    // counting the running thread's turn so far.
    fn measure(&mut self, now: Instant) -> u64 {
        let running = (self.current != self.idle && self.state[self.current] == State::Running)
            .then(|| self.vtime(self.current, now));
        if let Some(least) = self.ready().map(|t| self.vtime[t]).chain(running).min() {
            self.floor = self.floor.max(least);
        }
        self.floor
    }

    fn arrive(&mut self, t: usize) {
        self.state[t] = State::Ready;
        self.order[t] = self.arrivals;
        self.arrivals += 1;
    }

    /// Take ownership of a new thread. It starts level with the runnable
    /// thread that has used the least. False if this CPU already owns it.
    pub fn admit(&mut self, t: usize, now: Instant) -> bool {
        if self.state[t] != State::Absent {
            return false;
        }
        self.vtime[t] = self.measure(now);
        self.permit[t] = false;
        self.deadline[t] = None;
        self.arrive(t);
        true
    }

    /// Wake `t`. A sleeping thread becomes ready, at most half a slice
    /// behind the least virtual time of the others. The result is true if
    /// the CPU should choose again now: the woken thread is behind the
    /// running thread, or nothing is running but the idle thread. A thread
    /// that is running or ready keeps a permit for its next block.
    pub fn wake(&mut self, t: usize, now: Instant) -> bool {
        match self.state[t] {
            State::Sleeping => {
                let floor = self.measure(now);
                self.vtime[t] = self.vtime[t].max(floor.saturating_sub(self.slice / 2));
                self.deadline[t] = None;
                self.arrive(t);
                let c = self.current;
                c == self.idle
                    || self.state[c] != State::Running
                    || self.vtime[t] < self.vtime(c, now)
            }
            State::Running | State::Ready => {
                self.permit[t] = true;
                false
            }
            State::Absent | State::Exited => false,
        }
    }

    /// For the running thread: sleep until woken, unless a wakeup already
    /// arrived. True if the CPU must switch away. The idle thread never
    /// blocks.
    pub fn block(&mut self) -> bool {
        let t = self.current;
        assert!(t != self.idle && self.state[t] == State::Running);
        if core::mem::take(&mut self.permit[t]) {
            return false;
        }
        self.state[t] = State::Sleeping;
        true
    }

    /// Wake `t` once the clock reaches `deadline`, replacing any earlier
    /// request. Arm before blocking.
    pub fn arm(&mut self, t: usize, deadline: Instant) {
        assert!(!matches!(self.state[t], State::Absent | State::Exited));
        self.deadline[t] = Some(deadline);
    }

    /// Withdraw `t`'s deadline.
    pub fn disarm(&mut self, t: usize) {
        self.deadline[t] = None;
    }

    /// Wake every thread whose deadline has passed, earliest first. True
    /// if one of them should run now.
    pub fn expire(&mut self, now: Instant) -> bool {
        let mut urgent = false;
        while let Some(t) = (0..N)
            .filter(|&t| self.deadline[t].is_some_and(|d| d <= now))
            .min_by_key(|&t| self.deadline[t])
        {
            self.deadline[t] = None;
            urgent |= self.wake(t, now);
        }
        urgent
    }

    /// For the running thread: it has finished and runs no more.
    pub fn exit(&mut self) {
        let t = self.current;
        assert!(t != self.idle && self.state[t] == State::Running);
        self.state[t] = State::Exited;
        self.deadline[t] = None;
        self.permit[t] = false;
    }

    /// Whether the CPU should choose again: its turn has lasted a slice
    /// while another thread is ready, or it idles with work waiting.
    pub fn due(&self, now: Instant) -> bool {
        self.ready().next().is_some() && (self.current == self.idle || self.used(now) >= self.slice)
    }

    /// Choose the ready thread with the least virtual time, the running
    /// thread included, first come first served among equals. Returns the
    /// threads to switch from and to, or `None` if the running thread keeps
    /// the CPU, with a new turn.
    pub fn pick(&mut self, now: Instant) -> Option<(usize, usize)> {
        let from = self.current;
        self.vtime[from] += self.used(now);
        if from != self.idle {
            // It ran until now, even if it has just blocked or exited, so
            // threads that join or wake later start level with its progress.
            let least = self.ready().map(|t| self.vtime[t]).min();
            let least = least.map_or(self.vtime[from], |l| l.min(self.vtime[from]));
            self.floor = self.floor.max(least);
        }
        if self.state[from] == State::Running {
            if from == self.idle {
                self.state[from] = State::Ready;
            } else {
                self.arrive(from);
            }
        }
        let to = self
            .ready()
            .min_by_key(|&t| (self.vtime[t], self.order[t]))
            .unwrap_or(self.idle);
        self.state[to] = State::Running;
        self.current = to;
        self.since = now;
        if to != self.idle {
            // It has the least virtual time of every runnable thread.
            self.floor = self.floor.max(self.vtime[to]);
        }
        (to != from).then_some((from, to))
    }

    /// After switching away from `from`: release it if it exited. True
    /// if its slot is now free.
    pub fn finish(&mut self, from: usize) -> bool {
        if self.state[from] != State::Exited {
            return false;
        }
        self.state[from] = State::Absent;
        true
    }

    /// When the CPU needs a timer interrupt: the earliest deadline, or the
    /// end of the running thread's turn if another thread is ready. `None`
    /// means no timer at all.
    pub fn timer(&self) -> Option<Instant> {
        let turn = (self.current != self.idle && self.ready().next().is_some())
            .then(|| self.since + Duration::from_nanos(self.slice));
        self.deadline.iter().flatten().copied().chain(turn).min()
    }
}

impl<const N: usize> Default for Core<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{vec, vec::Vec};

    const N: usize = 8;
    const SHELL: usize = 0;
    const IDLE: usize = 1;
    const MS: u64 = 1_000_000;

    fn at(ms: u64) -> Instant {
        Instant::from_nanos(ms * MS)
    }

    fn started() -> Core<N> {
        let mut core = Core::new();
        core.start(SHELL, IDLE, at(0), SLICE);
        core
    }

    #[test]
    fn a_lone_thread_needs_no_timer_and_keeps_the_cpu() {
        let mut core = started();
        assert_eq!(core.timer(), None);
        assert!(!core.due(at(1000)));
        assert_eq!(core.pick(at(1000)), None);
        assert_eq!(core.current(), SHELL);
        // The shell blocks with no deadline. The CPU idles with no timer.
        assert!(core.block());
        assert_eq!(core.pick(at(1001)), Some((SHELL, IDLE)));
        assert_eq!(core.timer(), None);
        assert!(!core.due(at(5000)));
        assert_eq!(core.pick(at(5000)), None, "idle keeps an empty CPU");
    }

    #[test]
    fn busy_threads_take_turns_one_slice_each() {
        let mut core = started();
        for t in 2..5 {
            assert!(core.admit(t, at(0)));
        }
        assert!(!core.admit(2, at(0)), "admitted twice");
        assert!(core.block());
        let mut now = at(1);
        let mut order = Vec::new();
        let first = core.pick(now).unwrap();
        assert_eq!(first, (SHELL, 2));
        order.push(first.1);
        for _ in 0..9 {
            // Each runs until its turn ends, then the next one runs.
            assert_eq!(core.timer(), Some(now + SLICE));
            assert!(!core.due(now + (SLICE - Duration::from_nanos(1))));
            now = now + SLICE;
            assert!(core.due(now));
            let (from, to) = core.pick(now).unwrap();
            assert_eq!(from, *order.last().unwrap());
            assert_eq!(core.state(from), State::Ready);
            order.push(to);
        }
        assert_eq!(order, [2, 3, 4, 2, 3, 4, 2, 3, 4, 2]);
    }

    #[test]
    fn a_woken_sleeper_runs_next_and_preempts_busy_work() {
        let mut core = started();
        core.admit(2, at(0));
        core.admit(3, at(0));
        assert!(core.block());
        assert_eq!(core.pick(at(1)), Some((SHELL, 2)));
        // The shell sleeps while threads 2 and 3 take several turns.
        let mut now = at(1);
        for _ in 0..6 {
            now = now + SLICE;
            core.pick(now);
        }
        // A key wakes it. It has used the least, so it runs at once.
        assert!(core.wake(SHELL, now));
        assert_eq!(core.queue().next(), Some(SHELL));
        let busy = core.current();
        assert_eq!(core.pick(now), Some((busy, SHELL)));
        // Waking a thread that is running or ready leaves a permit only.
        assert!(!core.wake(SHELL, now));
        assert!(!core.wake(busy, now));
        assert_eq!(core.state(busy), State::Ready);
    }

    #[test]
    fn a_wakeup_before_blocking_is_not_lost() {
        let mut core = started();
        assert!(!core.wake(SHELL, at(0)));
        assert!(!core.block(), "blocked through a wakeup");
        assert_eq!(core.state(SHELL), State::Running);
        // The permit is used once.
        assert!(core.block());
        assert_eq!(core.state(SHELL), State::Sleeping);
    }

    #[test]
    fn deadlines_wake_only_due_sleepers_earliest_first() {
        let mut core = started();
        core.admit(2, at(0));
        core.admit(3, at(0));
        core.admit(4, at(0));
        // Threads 2, 3 and 4 run in turn and each sleeps until a deadline.
        for (t, ms) in [(2, 30), (3, 10), (4, 20)] {
            assert_eq!(core.pick(at(0)).map(|p| p.1), Some(t));
            core.arm(t, at(ms));
            assert!(core.block());
        }
        assert_eq!(core.pick(at(0)), Some((4, SHELL)));
        assert!(core.block());
        assert_eq!(core.pick(at(0)), Some((SHELL, IDLE)));
        assert_eq!(core.timer(), Some(at(10)));
        assert!(!core.expire(at(9)));
        assert!(core.expire(at(25)));
        assert_eq!(core.queue().collect::<Vec<_>>(), [3, 4]);
        assert_eq!(core.state(2), State::Sleeping);
        assert_eq!(core.timer(), Some(at(30)));
        assert!(core.due(at(25)), "the idle CPU should switch at once");
        // A withdrawn deadline wakes nothing.
        core.disarm(2);
        assert_eq!(core.timer(), None, "the idle CPU has no turn to end");
        assert!(!core.expire(at(1000)));
        assert_eq!(core.state(2), State::Sleeping);
    }

    #[test]
    fn a_deadline_that_passes_before_blocking_leaves_a_permit() {
        let mut core = started();
        core.arm(SHELL, at(5));
        assert!(!core.expire(at(6)));
        assert_eq!(core.deadline(SHELL), None);
        assert!(!core.block());
    }

    #[test]
    fn a_woken_sleeper_loses_its_deadline() {
        let mut core = started();
        core.arm(SHELL, at(20));
        assert!(core.block());
        core.pick(at(0));
        assert!(core.wake(SHELL, at(1)));
        assert_eq!(core.deadline(SHELL), None);
        assert_eq!(core.timer(), None);
    }

    #[test]
    fn an_exited_thread_is_released_after_the_switch() {
        let mut core = started();
        core.admit(2, at(0));
        assert!(core.block());
        assert_eq!(core.pick(at(10)), Some((SHELL, 2)));
        core.exit();
        assert_eq!(core.pick(at(11)), Some((2, IDLE)));
        assert_eq!(core.state(2), State::Exited);
        assert!(!core.wake(2, at(11)), "woke an exited thread");
        assert!(core.finish(2));
        assert_eq!(core.state(2), State::Absent);
        assert!(core.admit(2, at(12)), "a released slot can be reused");
    }

    #[test]
    fn the_turn_timer_runs_only_while_others_wait() {
        let mut core = started();
        assert_eq!(core.timer(), None);
        core.admit(2, at(0));
        assert_eq!(core.timer(), Some(at(0) + SLICE));
        core.arm(SHELL, at(3));
        assert_eq!(core.timer(), Some(at(3)));
        assert!(core.block());
        assert_eq!(core.pick(at(1)), Some((SHELL, 2)));
        // Thread 2 is alone among ready threads: only the deadline remains.
        assert_eq!(core.timer(), Some(at(3)));
        assert!(core.expire(at(3)), "the sleeper used less than thread 2");
        assert_eq!(core.timer(), Some(at(1) + SLICE));
    }

    #[test]
    fn a_new_thread_starts_level_with_the_least_used() {
        let mut core = started();
        // The shell runs alone for a second, then starts a thread. The new
        // thread may not claim that second as credit.
        assert!(core.admit(2, at(1000)));
        assert_eq!(core.vtime(2, at(1000)), core.vtime(SHELL, at(1000)));
        assert!(core.due(at(1000)), "the shell's turn is long over");
        assert_eq!(core.pick(at(1000)), Some((SHELL, 2)));
    }

    #[test]
    fn the_slice_is_a_parameter() {
        for ms in [1, 4, 25] {
            let mut core: Core<N> = Core::new();
            core.start(SHELL, IDLE, at(0), Duration::from_millis(ms));
            core.admit(2, at(0));
            assert_eq!(core.timer(), Some(at(ms)));
            assert!(!core.due(at(ms - 1)) && core.due(at(ms)));
        }
    }

    /// What a simulated thread does whenever it runs.
    #[derive(Clone, Copy, Debug)]
    enum Load {
        /// Never blocks.
        Busy,
        /// Runs `run` of CPU time, then sleeps for `sleep`.
        Bursts { run: u64, sleep: u64 },
        /// Waits without a deadline. An outside event wakes it every
        /// `period`, and it then needs `run` of CPU time.
        Events { period: u64, run: u64 },
    }

    /// One CPU running the given loads in event order, with a timer that
    /// fires `late` after each requested instant.
    struct Sim {
        core: Core<N>,
        loads: Vec<Load>,
        now: u64,
        cpu: Vec<u64>,
        burst: Vec<u64>,
        next_event: Vec<u64>,
        late: u64,
        // CPU time of each thread at every checkpoint.
        history: Vec<Vec<u64>>,
        // Wakeups of sleeping `Events` threads, and how many ran at once.
        events: u64,
        prompt: u64,
        // Steps since the clock last advanced.
        stuck: u32,
    }

    impl Sim {
        fn new(loads: Vec<Load>, slice: Duration, late: u64) -> Sim {
            let n = loads.len() + 2;
            assert!(n <= N);
            let mut core = Core::new();
            core.start(SHELL, IDLE, Instant::from_nanos(0), slice);
            // The shell in slot 0 just waits. Loads use slots 2 onward.
            assert!(core.block());
            core.pick(Instant::from_nanos(0));
            let mut next_event = vec![u64::MAX; n];
            for (i, load) in loads.iter().enumerate() {
                assert!(core.admit(i + 2, Instant::from_nanos(0)));
                if let Load::Events { period, .. } = load {
                    next_event[i + 2] = *period;
                }
            }
            core.pick(Instant::from_nanos(0));
            Sim {
                core,
                loads,
                now: 0,
                cpu: vec![0; n],
                burst: vec![0; n],
                next_event,
                late,
                history: Vec::new(),
                events: 0,
                prompt: 0,
                stuck: 0,
            }
        }

        fn instant(&self) -> Instant {
            Instant::from_nanos(self.now)
        }

        fn switch(&mut self) {
            let now = self.instant();
            if let Some((from, _)) = self.core.pick(now) {
                self.core.finish(from);
            }
        }

        // Advance to the next event and handle it.
        fn step(&mut self) {
            let current = self.core.current();
            // When the running thread finishes its burst.
            let done = match current.checked_sub(2).map(|i| self.loads[i]) {
                Some(Load::Bursts { run, .. }) | Some(Load::Events { run, .. }) => {
                    self.now + run.saturating_sub(self.burst[current])
                }
                _ => u64::MAX,
            };
            let timer = self
                .core
                .timer()
                .map_or(u64::MAX, |t| t.nanos().max(self.now) + self.late);
            let event = *self.next_event.iter().min().unwrap();
            let next = done.min(timer).min(event);
            assert!(next < u64::MAX, "nothing will ever happen");
            self.stuck = if next > self.now { 0 } else { self.stuck + 1 };
            assert!(self.stuck < 100, "the timer fires without effect");
            if current != IDLE {
                self.cpu[current] += next - self.now;
                self.burst[current] += next - self.now;
            }
            self.now = next;
            let now = self.instant();
            if next == done {
                self.burst[current] = 0;
                if let Load::Bursts { sleep, .. } = self.loads[current - 2] {
                    self.core.arm(current, now + Duration::from_nanos(sleep));
                }
                assert!(self.core.block());
                self.switch();
            } else if next == event {
                let t = (0..self.next_event.len())
                    .find(|&t| self.next_event[t] == event)
                    .unwrap();
                let Load::Events { period, .. } = self.loads[t - 2] else {
                    unreachable!()
                };
                self.next_event[t] += period;
                let sleeping = self.core.state(t) == State::Sleeping;
                if self.core.wake(t, now) {
                    self.switch();
                }
                if sleeping {
                    self.events += 1;
                    self.prompt += u64::from(self.core.current() == t);
                }
            } else if self.core.expire(now) || self.core.due(now) {
                self.switch();
            }
        }

        fn run(&mut self, until: u64, every: u64) {
            let mut checkpoint = 0;
            while self.now < until {
                self.step();
                if self.now >= checkpoint {
                    self.history.push(self.cpu.clone());
                    checkpoint = self.now + every;
                }
            }
        }

        /// The most CPU time any thread gained on busy thread `b` between
        /// any two checkpoints. Busy threads stay runnable throughout.
        fn worst_gain_on(&self, b: usize) -> i128 {
            let mut worst = i128::MIN;
            for (i, early) in self.history.iter().enumerate() {
                for late in &self.history[i + 1..] {
                    for t in 2..self.cpu.len() {
                        let gain = i128::from(late[t] - early[t]) - i128::from(late[b] - early[b]);
                        worst = worst.max(gain);
                    }
                }
            }
            worst
        }
    }

    // The documented bound: three slices plus two late timer interrupts.
    fn bound(slice: Duration, late: u64) -> i128 {
        (3 * slice.as_nanos() + 2 * u128::from(late)) as i128
    }

    // The owner's regression: a thread that wakes often must not starve a
    // thread that stays runnable. Under a policy that ran every woken
    // thread first with a fresh slice, the burst thread here would take
    // 99% of the CPU.
    #[test]
    fn a_frequent_waker_cannot_starve_a_busy_thread() {
        for (slice, late) in [(SLICE, 0), (SLICE, MS / 2), (Duration::from_millis(3), 0)] {
            let run = slice.as_nanos() as u64 * 99 / 100;
            let mut sim = Sim::new(
                vec![
                    Load::Busy,
                    Load::Bursts {
                        run,
                        sleep: run / 99,
                    },
                ],
                slice,
                late,
            );
            sim.run(10_000 * MS, 50 * MS);
            let (busy, waker) = (sim.cpu[2], sim.cpu[3]);
            assert!(busy + waker >= 9_990 * MS, "the CPU idled: {busy} {waker}");
            assert!(
                sim.worst_gain_on(2) <= bound(slice, late),
                "{slice:?} late {late}: busy {busy} waker {waker}, gain {}",
                sim.worst_gain_on(2)
            );
        }
    }

    // Two threads that take turns sleeping could keep a naive scheduler
    // busy forever, each waking while the other runs.
    #[test]
    fn alternating_wakers_cannot_starve_busy_threads() {
        let run = 8 * MS;
        let mut sim = Sim::new(
            vec![
                Load::Busy,
                Load::Bursts { run, sleep: MS },
                Load::Bursts { run, sleep: 2 * MS },
                Load::Busy,
            ],
            SLICE,
            0,
        );
        sim.run(10_000 * MS, 50 * MS);
        for busy in [2, 5] {
            assert!(sim.worst_gain_on(busy) <= bound(SLICE, 0), "{:?}", sim.cpu);
        }
        // Equal shares within the bound over the whole run.
        let least = *sim.cpu[2..].iter().min().unwrap();
        let most = *sim.cpu[2..].iter().max().unwrap();
        assert!(most - least <= 3 * SLICE.as_nanos() as u64, "{:?}", sim.cpu);
    }

    // A thread that sleeps most of the time and needs little CPU, like the
    // shell waiting for keys, runs at once on every wakeup however many
    // threads are busy.
    #[test]
    fn interactive_wakeups_run_at_once_beside_busy_threads() {
        let mut sim = Sim::new(
            vec![
                Load::Busy,
                Load::Busy,
                Load::Busy,
                Load::Events {
                    period: 37 * MS,
                    run: MS / 2,
                },
                Load::Bursts {
                    run: 9 * MS,
                    sleep: MS,
                },
            ],
            SLICE,
            0,
        );
        sim.run(5_000 * MS, 100 * MS);
        assert!(sim.events > 100);
        assert_eq!(sim.prompt, sim.events, "an interactive wakeup waited");
        for busy in 2..5 {
            assert!(sim.worst_gain_on(busy) <= bound(SLICE, 0), "{:?}", sim.cpu);
        }
    }

    // Random operations, checking after every step that each owned thread
    // is in exactly one place, that the timer is armed exactly when needed
    // and that virtual times stay within the bounds the fairness argument
    // relies on. Without new wakeups, every ready thread then runs within
    // a bounded number of passes.
    #[test]
    fn random_operations_keep_every_thread_in_one_place() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let slice = SLICE.as_nanos() as u64;
        let (mut switches, mut wakes, mut expiries) = (0, 0, 0);
        for round in 0..300 {
            let mut core: Core<N> = Core::new();
            core.start(SHELL, IDLE, at(0), SLICE);
            let mut now = 0u64;
            // The longest a turn ran past its end while others waited.
            let mut overrun = 0u64;
            for step in 0..400 {
                now += next(4 * MS);
                let time = Instant::from_nanos(now);
                let t = next(N as u64) as usize;
                let before = core.state(t);
                match next(9) {
                    0 => {
                        assert_eq!(core.admit(t, time), before == State::Absent);
                    }
                    1 => {
                        let urgent = core.wake(t, time);
                        if before == State::Sleeping {
                            wakes += 1;
                            assert_eq!(core.state(t), State::Ready);
                            assert_eq!(core.deadline(t), None);
                            let c = core.current();
                            let behind = core.vtime(t, time) < core.vtime(c, time);
                            let stopped = core.state(c) != State::Running;
                            assert_eq!(urgent, c == IDLE || stopped || behind);
                        } else {
                            assert!(!urgent && core.state(t) == before);
                        }
                    }
                    2 if core.current() != IDLE && core.state(core.current()) == State::Running => {
                        core.block();
                    }
                    3 if matches!(before, State::Ready | State::Running | State::Sleeping) => {
                        core.arm(t, time + Duration::from_nanos(next(20 * MS)));
                    }
                    4 => core.disarm(t),
                    5 => {
                        let due: Vec<usize> = (0..N)
                            .filter(|&t| core.deadline(t).is_some_and(|d| d <= time))
                            .collect();
                        core.expire(time);
                        for t in due {
                            assert_eq!(core.deadline(t), None);
                            expiries += 1;
                        }
                    }
                    6 if core.current() != IDLE && core.state(core.current()) == State::Running => {
                        core.exit();
                    }
                    _ => {
                        if core.current() != IDLE && core.queue().next().is_some() {
                            overrun = overrun.max(core.used(time).saturating_sub(slice));
                        }
                        if let Some((from, to)) = core.pick(time) {
                            switches += 1;
                            assert_eq!(core.current(), to);
                            let exited = core.state(from) == State::Exited;
                            assert_eq!(core.finish(from), exited);
                        }
                        // The chosen thread has the least virtual time.
                        let chosen = core.vtime(core.current(), time);
                        for q in core.queue() {
                            assert!(core.current() == IDLE || chosen <= core.vtime(q, time));
                        }
                    }
                }
                let queued: Vec<usize> = core.queue().collect();
                let floor = core.floor();
                for t in 0..N {
                    let s = core.state(t);
                    assert_eq!(
                        queued.iter().filter(|&&q| q == t).count(),
                        usize::from(s == State::Ready && t != IDLE),
                        "round {round} step {step} thread {t}"
                    );
                    if s == State::Running {
                        assert_eq!(t, core.current());
                    }
                    if t == IDLE {
                        continue;
                    }
                    // No runnable thread trails the floor by more than
                    // half a slice, and no ready thread leads it by more
                    // than a slice and the longest overrun.
                    if matches!(s, State::Ready | State::Running) {
                        assert!(
                            core.vtime(t, time) + slice / 2 >= floor,
                            "{round} {step} {t}"
                        );
                    }
                    if s == State::Ready {
                        assert!(
                            core.vtime[t] <= floor + slice + overrun,
                            "{round} {step} {t}"
                        );
                    }
                }
                let deadlines = (0..N).filter_map(|t| core.deadline(t)).min();
                let turn =
                    (core.current() != IDLE && !queued.is_empty()).then(|| core.since + SLICE);
                assert_eq!(core.timer(), deadlines.into_iter().chain(turn).min());
            }
            // Without wakeups, every ready thread runs once the others have
            // caught up with it. None leads by more than a slice and a half
            // plus the overrun, so a few passes suffice.
            let waiting: Vec<usize> = core.queue().collect();
            let passes = 3 + (overrun / slice) as usize;
            let mut ran = Vec::new();
            for _ in 0..=waiting.len() * passes {
                now += slice;
                if let Some((from, to)) = core.pick(Instant::from_nanos(now)) {
                    core.finish(from);
                    ran.push(to);
                }
            }
            for t in waiting {
                assert!(ran.contains(&t), "thread {t} starved in round {round}");
            }
        }
        assert!(
            switches > 1000 && wakes > 100 && expiries > 100,
            "{switches} {wakes} {expiries}"
        );
    }
}
