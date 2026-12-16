//! Choosing which thread a CPU runs next. Each CPU has a `Core` for the
//! threads it owns: the one it is running, a queue of ready threads and
//! the deadlines of threads waiting for a timer. The kernel guards each
//! Core with that CPU's lock and performs the context switch itself. See
//! docs/DESIGN.md#threads.
//!
//! Threads are slot numbers below `N`. A thread woken from a wait goes to
//! the front of the queue, so a key press is handled before busy work
//! continues. A thread that used up its slice goes to the back, so every
//! ready thread runs within one slice per thread ahead of it. A wakeup
//! for a thread that has not blocked yet leaves a permit, and its next
//! block returns at once, so no wakeup is lost.
//!
//! The idle thread runs only when nothing else is ready. It never waits
//! in the queue.
use crate::clock::Instant;
use core::time::Duration;

/// How long a busy thread runs while others are ready. Woken threads
/// preempt it at once, so this bounds fairness between busy threads,
/// not input latency. It matches the PIT tick of the PIC diagnostic path.
pub const SLICE: Duration = Duration::from_millis(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Not owned by this CPU.
    Absent,
    /// Waiting in the queue for its turn.
    Ready,
    /// This CPU is running it.
    Running,
    /// Blocked until a wakeup or its deadline.
    Sleeping,
    /// Finished. Released once the CPU has switched away from it.
    Exited,
}

/// A ring of thread numbers. A thread is in it at most once, so `N`
/// places always suffice.
struct Ring<const N: usize> {
    slots: [u16; N],
    head: usize,
    len: usize,
}

impl<const N: usize> Ring<N> {
    const fn new() -> Self {
        Self {
            slots: [0; N],
            head: 0,
            len: 0,
        }
    }
    fn push_back(&mut self, t: usize) {
        assert!(self.len < N, "ready queue overflow");
        self.slots[(self.head + self.len) % N] = t as u16;
        self.len += 1;
    }
    fn push_front(&mut self, t: usize) {
        assert!(self.len < N, "ready queue overflow");
        self.head = (self.head + N - 1) % N;
        self.slots[self.head] = t as u16;
        self.len += 1;
    }
    fn pop_front(&mut self) -> Option<usize> {
        if self.len == 0 {
            return None;
        }
        let t = self.slots[self.head];
        self.head = (self.head + 1) % N;
        self.len -= 1;
        Some(t.into())
    }
    fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.len).map(|i| self.slots[(self.head + i) % N].into())
    }
}

/// The threads one CPU owns.
pub struct Core<const N: usize> {
    state: [State; N],
    permit: [bool; N],
    deadline: [Option<Instant>; N],
    ready: Ring<N>,
    current: usize,
    idle: usize,
    slice_end: Instant,
}

impl<const N: usize> Core<N> {
    const _FITS: () = assert!(N > 1 && N <= u16::MAX as usize);

    pub const fn new() -> Self {
        let () = Self::_FITS;
        Self {
            state: [State::Absent; N],
            permit: [false; N],
            deadline: [None; N],
            ready: Ring::new(),
            current: 0,
            idle: 0,
            slice_end: Instant::from_nanos(0),
        }
    }

    /// Adopt `current`, which is already running, and `idle`, which runs
    /// whenever no other thread is ready.
    pub fn start(&mut self, current: usize, idle: usize, now: Instant) {
        assert!(current != idle && self.state.iter().all(|&s| s == State::Absent));
        self.state[current] = State::Running;
        self.state[idle] = State::Ready;
        self.current = current;
        self.idle = idle;
        self.slice_end = now + SLICE;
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

    /// Ready threads waiting for this CPU, in the order they will run.
    pub fn queue(&self) -> impl Iterator<Item = usize> + '_ {
        self.ready.iter()
    }

    /// Take ownership of a new thread, ready to run after those already
    /// waiting. False if this CPU already owns it.
    pub fn admit(&mut self, t: usize) -> bool {
        if self.state[t] != State::Absent {
            return false;
        }
        self.state[t] = State::Ready;
        self.permit[t] = false;
        self.deadline[t] = None;
        self.ready.push_back(t);
        true
    }

    /// Wake `t`. A sleeping thread becomes ready at the front of the
    /// queue and the result is true: the CPU should switch to it. A thread
    /// that is running or ready keeps a permit for its next block.
    pub fn wake(&mut self, t: usize) -> bool {
        match self.state[t] {
            State::Sleeping => {
                self.state[t] = State::Ready;
                self.deadline[t] = None;
                self.ready.push_front(t);
                true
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

    /// Wake every thread whose deadline has passed. True if any became
    /// ready, earliest deadline first.
    pub fn expire(&mut self, now: Instant) -> bool {
        let mut woke = false;
        // Wake the latest first, so the earliest ends up at the front.
        while let Some(t) = (0..N)
            .filter(|&t| self.deadline[t].is_some_and(|d| d <= now))
            .max_by_key(|&t| self.deadline[t])
        {
            self.deadline[t] = None;
            woke |= self.wake(t);
        }
        woke
    }

    /// For the running thread: it has finished and runs no more.
    pub fn exit(&mut self) {
        let t = self.current;
        assert!(t != self.idle && self.state[t] == State::Running);
        self.state[t] = State::Exited;
        self.deadline[t] = None;
        self.permit[t] = false;
    }

    /// Whether the running thread should give way now: its slice ended
    /// while another thread is ready, or the CPU idles with work waiting.
    pub fn due(&self, now: Instant) -> bool {
        self.ready.len > 0 && (self.current == self.idle || now >= self.slice_end)
    }

    /// Choose the next thread. A running thread goes to the back of the
    /// queue. Returns the threads to switch from and to, or `None` if the
    /// current thread keeps the CPU, with a fresh slice.
    pub fn pick(&mut self, now: Instant) -> Option<(usize, usize)> {
        let from = self.current;
        if self.state[from] == State::Running {
            self.state[from] = State::Ready;
            if from != self.idle {
                self.ready.push_back(from);
            }
        }
        let to = self.ready.pop_front().unwrap_or(self.idle);
        self.state[to] = State::Running;
        self.current = to;
        self.slice_end = now + SLICE;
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
    /// end of the running thread's slice if another thread is ready.
    /// `None` means no timer at all.
    pub fn timer(&self) -> Option<Instant> {
        let slice = (self.ready.len > 0 && self.current != self.idle).then_some(self.slice_end);
        self.deadline.iter().flatten().copied().chain(slice).min()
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
    use std::{collections::VecDeque, vec::Vec};

    const N: usize = 8;
    const SHELL: usize = 0;
    const IDLE: usize = 1;

    fn at(ms: u64) -> Instant {
        Instant::from_nanos(ms * 1_000_000)
    }

    fn started() -> Core<N> {
        let mut core = Core::new();
        core.start(SHELL, IDLE, at(0));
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
            assert!(core.admit(t));
        }
        assert!(!core.admit(2), "admitted twice");
        assert!(core.block());
        let mut now = at(1);
        let mut order = Vec::new();
        let first = core.pick(now).unwrap();
        assert_eq!(first, (SHELL, 2));
        order.push(first.1);
        for _ in 0..9 {
            // Each runs until its slice ends, then the next one runs.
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
    fn a_woken_thread_runs_next_and_preempts_busy_work() {
        let mut core = started();
        core.admit(2);
        core.admit(3);
        assert!(core.block());
        assert_eq!(core.pick(at(1)), Some((SHELL, 2)));
        // A key wakes the shell while thread 2 is busy.
        assert!(core.wake(SHELL));
        assert_eq!(core.queue().collect::<Vec<_>>(), [SHELL, 3]);
        assert_eq!(core.pick(at(2)), Some((2, SHELL)));
        assert_eq!(core.queue().collect::<Vec<_>>(), [3, 2]);
        // Waking a thread that is running or ready leaves a permit only.
        assert!(!core.wake(SHELL));
        assert!(!core.wake(3));
        assert_eq!(core.queue().collect::<Vec<_>>(), [3, 2]);
    }

    #[test]
    fn a_wakeup_before_blocking_is_not_lost() {
        let mut core = started();
        assert!(!core.wake(SHELL));
        assert!(!core.block(), "blocked through a wakeup");
        assert_eq!(core.state(SHELL), State::Running);
        // The permit is used once.
        assert!(core.block());
        assert_eq!(core.state(SHELL), State::Sleeping);
    }

    #[test]
    fn deadlines_wake_only_due_sleepers_earliest_first() {
        let mut core = started();
        core.admit(2);
        core.admit(3);
        core.admit(4);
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
        assert_eq!(core.timer(), None, "the idle CPU has no slice to end");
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
        assert!(core.wake(SHELL));
        assert_eq!(core.deadline(SHELL), None);
        assert_eq!(core.timer(), None);
    }

    #[test]
    fn an_exited_thread_is_released_after_the_switch() {
        let mut core = started();
        core.admit(2);
        assert_eq!(core.pick(at(10)), Some((SHELL, 2)));
        core.exit();
        assert!(!core.finish(SHELL));
        assert_eq!(core.pick(at(11)), Some((2, SHELL)));
        assert_eq!(core.state(2), State::Exited);
        assert!(!core.wake(2), "woke an exited thread");
        assert!(core.finish(2));
        assert_eq!(core.state(2), State::Absent);
        assert!(core.admit(2), "a released slot can be reused");
    }

    #[test]
    fn the_slice_timer_runs_only_while_others_wait() {
        let mut core = started();
        assert_eq!(core.timer(), None);
        core.admit(2);
        assert_eq!(core.timer(), Some(at(0) + SLICE));
        core.arm(SHELL, at(3));
        assert_eq!(core.timer(), Some(at(3)));
        assert!(core.block());
        assert_eq!(core.pick(at(1)), Some((SHELL, 2)));
        // Thread 2 is alone among ready threads: only the deadline remains.
        assert_eq!(core.timer(), Some(at(3)));
        assert!(core.expire(at(3)));
        assert!(core.due(at(3)) || core.queue().next() == Some(SHELL));
        assert_eq!(core.timer(), Some(at(1) + SLICE));
    }

    // Random operations against an independent model. After every step,
    // each owned thread is in exactly one place, the queue holds exactly
    // the ready threads and the model agrees on the order. Without new
    // wakeups, every ready thread runs within one pass of the queue.
    #[test]
    fn random_operations_keep_every_thread_in_one_place() {
        #[derive(Clone, Copy, PartialEq, Debug)]
        enum M {
            Absent,
            Ready,
            Running,
            Sleeping,
            Exited,
        }
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let (mut switches, mut wakes, mut expiries) = (0, 0, 0);
        for round in 0..300 {
            let mut core: Core<N> = Core::new();
            core.start(SHELL, IDLE, at(0));
            let mut model = [M::Absent; N];
            model[SHELL] = M::Running;
            model[IDLE] = M::Ready;
            let mut queue: VecDeque<usize> = VecDeque::new();
            let mut permit = [false; N];
            let mut deadline: [Option<u64>; N] = [None; N];
            let mut current = SHELL;
            let mut now = 0u64;
            for step in 0..400 {
                now += next(4);
                let t = next(N as u64) as usize;
                match next(9) {
                    0 => {
                        let admitted = core.admit(t);
                        assert_eq!(admitted, model[t] == M::Absent);
                        if admitted {
                            model[t] = M::Ready;
                            queue.push_back(t);
                        }
                    }
                    1 => {
                        let woke = core.wake(t);
                        assert_eq!(woke, model[t] == M::Sleeping, "round {round} step {step}");
                        match model[t] {
                            M::Sleeping => {
                                model[t] = M::Ready;
                                deadline[t] = None;
                                queue.push_front(t);
                                wakes += 1;
                            }
                            M::Running | M::Ready => permit[t] = true,
                            _ => {}
                        }
                    }
                    2 if current != IDLE && model[current] == M::Running => {
                        assert_eq!(core.block(), !permit[current]);
                        if permit[current] {
                            permit[current] = false;
                        } else {
                            model[current] = M::Sleeping;
                        }
                    }
                    3 if matches!(model[t], M::Ready | M::Running | M::Sleeping) => {
                        let d = now + next(20);
                        core.arm(t, at(d));
                        deadline[t] = Some(d);
                    }
                    4 => {
                        core.disarm(t);
                        deadline[t] = None;
                    }
                    5 => {
                        let woke = core.expire(at(now));
                        let mut due: Vec<usize> = (0..N)
                            .filter(|&t| deadline[t].is_some_and(|d| d <= now))
                            .collect();
                        // The latest wakes first, so the earliest is at the
                        // front. Ties go to the lowest slot.
                        due.sort_by_key(|&t| std::cmp::Reverse((deadline[t], t)));
                        let mut expect = false;
                        for t in due {
                            deadline[t] = None;
                            match model[t] {
                                M::Sleeping => {
                                    model[t] = M::Ready;
                                    queue.push_front(t);
                                    expect = true;
                                    expiries += 1;
                                }
                                M::Running | M::Ready => permit[t] = true,
                                _ => {}
                            }
                        }
                        assert_eq!(woke, expect);
                    }
                    6 if current != IDLE && model[current] == M::Running => {
                        core.exit();
                        model[current] = M::Exited;
                        deadline[current] = None;
                        permit[current] = false;
                    }
                    _ => {
                        let from = current;
                        if model[from] == M::Running {
                            model[from] = M::Ready;
                            if from != IDLE {
                                queue.push_back(from);
                            }
                        }
                        let to = queue.pop_front().unwrap_or(IDLE);
                        model[to] = M::Running;
                        current = to;
                        let picked = core.pick(at(now));
                        assert_eq!(picked, (to != from).then_some((from, to)));
                        // The kernel finishes right after the switch.
                        if picked.is_some() {
                            switches += 1;
                            assert_eq!(core.finish(from), model[from] == M::Exited);
                            if model[from] == M::Exited {
                                model[from] = M::Absent;
                            }
                        }
                    }
                }
                let in_queue: Vec<usize> = core.queue().collect();
                assert_eq!(in_queue, queue.iter().copied().collect::<Vec<_>>());
                assert_eq!(core.current(), current);
                for t in 0..N {
                    let s = core.state(t);
                    let expected = match model[t] {
                        M::Absent => State::Absent,
                        M::Ready => State::Ready,
                        M::Running => State::Running,
                        M::Sleeping => State::Sleeping,
                        M::Exited => State::Exited,
                    };
                    assert_eq!(s, expected, "round {round} step {step} thread {t}");
                    assert_eq!(core.deadline(t).map(|d| d.nanos() / 1_000_000), deadline[t]);
                    let queued = in_queue.iter().filter(|&&q| q == t).count();
                    assert_eq!(queued, usize::from(s == State::Ready && t != IDLE));
                    // The current thread may have blocked or exited
                    // since the last pick.
                    if s == State::Running {
                        assert_eq!(t, current);
                    }
                }
                // The timer covers the earliest deadline and, while others
                // wait, the end of the slice.
                if let Some(d) = deadline.iter().flatten().min() {
                    assert!(core.timer().is_some_and(|t| t <= at(*d)));
                } else if queue.is_empty() || current == IDLE {
                    assert_eq!(core.timer(), None, "a timer with nothing to wait for");
                }
            }
            // Without wakeups, every ready thread runs within one pass.
            let waiting: Vec<usize> = core.queue().collect();
            let mut ran = Vec::new();
            for _ in 0..=waiting.len() {
                now += 10;
                if let Some((from, to)) = core.pick(at(now)) {
                    core.finish(from);
                    ran.push(to);
                }
            }
            for t in waiting {
                assert!(ran.contains(&t), "thread {t} starved in round {round}");
            }
        }
        // The operations actually exercised the interesting paths.
        assert!(
            switches > 1000 && wakes > 100 && expiries > 100,
            "{switches} {wakes} {expiries}"
        );
    }
}
