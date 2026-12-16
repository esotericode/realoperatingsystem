//! Kernel threads and the scheduler on each CPU. See docs/DESIGN.md#threads.
//!
//! Every thread has a slot in one table and its own guarded stack. The
//! shell keeps the boot stack. Each CPU that schedules threads owns a
//! `realos::sched::Core`, behind that CPU's lock, which holds the state
//! of the threads it runs. Today only the boot CPU schedules threads.
//! The other CPUs still take jobs through their mailboxes.
//!
//! A thread runs until it blocks, exits or is preempted. The Core decides
//! which thread runs and when a turn ends. This module switches stacks and
//! programs the timer it asks for: the local timer, or the PIT's tick on
//! the PIC path. An interrupt that wakes a thread switches to it on the
//! way out. A thread holding a lock is never switched out: every lock
//! disables preemption, and a switch requested meanwhile waits for the
//! release.
//!
//! The spawning thread owns a thread and may stop it. Stopping is
//! cooperative. The request wakes the thread and ends any wait it is in,
//! and every later wait, with `Wait::Stopped`. The thread returns and
//! drops whatever it held. Its slot and stack are then free for the next
//! thread. The stack stays mapped for reuse, because unmapping it would
//! need a TLB shootdown on every CPU. A thread that exits asks every thread
//! it owns to stop and hands them to its own owner.
use crate::{
    apic, clock,
    console::{Console, Ink},
    cpus::{self, Cpu},
    memory::{self, Memory},
    sync::{IrqLock, Local},
};
use core::{
    arch::{asm, global_asm},
    cell::UnsafeCell,
    fmt::Write,
    sync::atomic::{
        AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize,
        Ordering::{AcqRel, Acquire, Relaxed, Release},
    },
    time::Duration,
};
use realos::{
    clock::Instant,
    lock::Cpu as _,
    sched::{Core, SLICE, State},
    wait::Doorbell,
};

/// Thread slots. The shell, each scheduling CPU's idle thread and every
/// worker take one.
pub const MAX: usize = 128;
/// How long `stop` waits for a thread to finish. A thread that checks for
/// requests between short steps stops within one step. A longer wait means
/// it ignores the request, and the shell reports that.
const STOP_WAIT: Duration = Duration::from_secs(1);

/// What a thread runs. It gets the argument given to `spawn`.
pub type Body = fn(u64);

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Free = 0,
    Shell,
    Idle,
    Spin,
    Nap,
    Park,
    #[cfg(feature = "fault-tests")]
    Fault,
}

impl Kind {
    fn from(raw: u8) -> Kind {
        match raw {
            1 => Kind::Shell,
            2 => Kind::Idle,
            3 => Kind::Spin,
            4 => Kind::Nap,
            5 => Kind::Park,
            #[cfg(feature = "fault-tests")]
            6 => Kind::Fault,
            _ => Kind::Free,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Kind::Free => "free",
            Kind::Shell => "shell",
            Kind::Idle => "idle",
            Kind::Spin => "spin",
            Kind::Nap => "nap",
            Kind::Park => "park",
            #[cfg(feature = "fault-tests")]
            Kind::Fault => "fault",
        }
    }
}

/// One slot of the thread table.
pub struct Thread {
    // Claimed by a compare-exchange from Free. A live thread's id is
    // nonzero and never reused, so an old id cannot name a new thread.
    kind: AtomicU8,
    id: AtomicU64,
    // The id of the thread that may stop it. Zero for system threads. When
    // the owner exits, its owner takes over.
    owner: AtomicU64,
    // The CPU whose Core holds its state.
    cpu: AtomicU32,
    // Saved while switched out. See `switch`.
    rsp: UnsafeCell<u64>,
    entry: AtomicUsize,
    arg: AtomicU64,
    // The id of the thread asked to stop, so a request for an exited
    // thread cannot stop a later one in the same slot.
    stop: AtomicU64,
    // A thread waiting for this one to finish.
    joiner: Doorbell,
    runs: AtomicU64,
    preempted: AtomicU64,
    runtime: AtomicU64,
    work: AtomicU64,
}

// SAFETY: every field but `rsp` is atomic. `rsp` is written by the CPU
// that switches the thread out and read by the CPU that switches it back
// in. Only the CPU owning a Core takes threads from it, under its lock,
// and only after the switch that saved `rsp` completed.
unsafe impl Sync for Thread {}

impl Thread {
    const fn new() -> Thread {
        Thread {
            kind: AtomicU8::new(Kind::Free as u8),
            id: AtomicU64::new(0),
            owner: AtomicU64::new(0),
            cpu: AtomicU32::new(0),
            rsp: UnsafeCell::new(0),
            entry: AtomicUsize::new(0),
            arg: AtomicU64::new(0),
            stop: AtomicU64::new(0),
            joiner: Doorbell::new(),
            runs: AtomicU64::new(0),
            preempted: AtomicU64::new(0),
            runtime: AtomicU64::new(0),
            work: AtomicU64::new(0),
        }
    }
    fn kind(&self) -> Kind {
        Kind::from(self.kind.load(Acquire))
    }
}

static THREADS: [Thread; MAX] = [const { Thread::new() }; MAX];
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// One CPU's scheduler.
pub struct Sched {
    core: IrqLock<Core<MAX>>,
    started: AtomicBool,
    // The thread this CPU just switched away from, for `finish`.
    previous: AtomicU32,
    // When this CPU last switched threads, in clock nanoseconds.
    switched: AtomicU64,
}

impl Sched {
    pub const fn new() -> Sched {
        Sched {
            core: IrqLock::new("Run queue", Core::new()),
            started: AtomicBool::new(false),
            previous: AtomicU32::new(0),
            switched: AtomicU64::new(0),
        }
    }
    pub fn started(&self) -> bool {
        self.started.load(Acquire)
    }
}

impl Default for Sched {
    fn default() -> Self {
        Self::new()
    }
}

// Save the callee-saved registers on this stack and its pointer in
// `[rdi]`, then continue the thread whose saved pointer is in `rsi`.
// The caller masks interrupts. Each thread restores its own interrupt
// state after the switch returns, or in `thread_start`. The kernel uses
// no SIMD or x87 registers, so these are all the registers to keep.
//
// A new thread's stack holds zeros for the registers, its slot in r12
// and `thread_entry` as the return address, just below the stack's top.
// After `ret` the stack pointer is that 16-byte aligned top, so the call
// below enters `thread_start` as the System V ABI expects.
global_asm!(
    ".global switch_stacks",
    ".global thread_entry",
    "switch_stacks:",
    "push rbp",
    "push rbx",
    "push r12",
    "push r13",
    "push r14",
    "push r15",
    "mov [rdi], rsp",
    "mov rsp, rsi",
    "pop r15",
    "pop r14",
    "pop r13",
    "pop r12",
    "pop rbx",
    "pop rbp",
    "ret",
    "thread_entry:",
    "mov rdi, r12",
    "xor ebp, ebp",
    "call {start}",
    "ud2",
    start = sym thread_start,
);

unsafe extern "C" {
    fn switch_stacks(save: *mut u64, load: u64);
    fn thread_entry();
}

/// The thread running on this CPU, if it schedules threads.
pub fn current() -> Option<usize> {
    match cpus::thread() {
        u32::MAX => None,
        slot => Some(slot as usize),
    }
}

fn current_id() -> u64 {
    current().map_or(0, |slot| THREADS[slot].id.load(Relaxed))
}

/// Adopt the shell, which is running on the boot stack, as the boot
/// CPU's first thread and give that CPU an idle thread. Interrupts and
/// the timer already work. Call once, on the boot CPU.
pub fn start(memory: &mut Memory) {
    crate::boot::enter(crate::boot::Stage::Threads);
    let cpu = cpus::this();
    assert!(cpu.number() == 0 && !cpu.sched.started());
    let shell = 0;
    let idle = claim(Kind::Idle, 1).expect("idle thread slot");
    let shell_id = adopt(shell, Kind::Shell);
    prepare(memory, idle, idle_loop, 0).expect("cannot map the idle thread's stack");
    THREADS[idle].owner.store(0, Relaxed);
    publish(idle);
    let now = clock::now();
    cpu.sched.switched.store(now.nanos(), Relaxed);
    cpu.sched.core.lock().start(shell, idle, now, SLICE);
    cpu.thread.store(shell as u32, Relaxed);
    cpu.sched.started.store(true, Release);
    let _ = writeln!(
        crate::hardware::Serial,
        "[threads] shell is thread {shell_id}, idle thread {} on CPU 0",
        THREADS[idle].id.load(Relaxed)
    );
}

/// Take a free slot for a thread of `kind`, starting at `from`.
fn claim(kind: Kind, from: usize) -> Option<usize> {
    (from..MAX).find(|&slot| {
        THREADS[slot]
            .kind
            .compare_exchange(Kind::Free as u8, kind as u8, AcqRel, Relaxed)
            .is_ok()
    })
}

/// Record the code already running on this stack as a thread.
fn adopt(slot: usize, kind: Kind) -> u64 {
    let t = &THREADS[slot];
    t.kind
        .compare_exchange(Kind::Free as u8, kind as u8, AcqRel, Relaxed)
        .expect("slot taken");
    let id = NEXT_ID.fetch_add(1, Relaxed);
    t.runs.store(1, Relaxed);
    t.id.store(id, Release);
    id
}

/// Give a claimed slot a stack whose first switch enters `body`.
fn prepare(memory: &mut Memory, slot: usize, body: Body, arg: u64) -> Result<(), &'static str> {
    let stack = memory.map_thread_stack(slot)?;
    let t = &THREADS[slot];
    t.owner.store(current_id(), Relaxed);
    t.cpu.store(0, Relaxed);
    t.stop.store(0, Relaxed);
    for counter in [&t.runs, &t.preempted, &t.runtime, &t.work] {
        counter.store(0, Relaxed);
    }
    t.entry.store(body as usize, Relaxed);
    t.arg.store(arg, Relaxed);
    // r15, r14, r13, r12 = slot, rbx, rbp, then the return address.
    let frame = [0, 0, 0, slot as u64, 0, 0, thread_entry as *const () as u64];
    let rsp = stack.top - 8 * frame.len() as u64;
    let base = core::ptr::with_exposed_provenance_mut::<u64>(rsp as usize);
    // SAFETY: the stack is mapped read-write for the rest of the boot and
    // belongs to this claimed slot alone. No thread runs on it.
    unsafe {
        for (i, word) in frame.into_iter().enumerate() {
            base.add(i).write(word);
        }
        *t.rsp.get() = rsp;
    }
    Ok(())
}

/// Give a prepared slot its id, which makes it visible.
fn publish(slot: usize) -> u64 {
    let id = NEXT_ID.fetch_add(1, Relaxed);
    THREADS[slot].id.store(id, Release);
    id
}

/// Start a thread that runs `body(arg)` on the boot CPU, owned by the
/// caller. Returns its id. Only the shell and boot code have `Memory`,
/// and both run on the boot CPU, whose timer `spawn` reprograms.
pub fn spawn(memory: &mut Memory, kind: Kind, body: Body, arg: u64) -> Result<u64, &'static str> {
    let cpu = cpus::this();
    assert!(cpu.number() == 0, "spawn outside the boot CPU");
    if !cpu.sched.started() {
        return Err("Threads have not started.");
    }
    let slot = claim(kind, 0).ok_or("No free thread slots.")?;
    if let Err(e) = prepare(memory, slot, body, arg) {
        THREADS[slot].kind.store(Kind::Free as u8, Release);
        return Err(e);
    }
    let id = publish(slot);
    let now = clock::now();
    let mut core = cpu.sched.core.lock();
    assert!(core.admit(slot, now), "thread slot still owned");
    program(&core, now);
    Ok(id)
}

/// Arm or disarm this CPU's timer for what its Core needs next. Call on
/// the CPU that owns `core`, with its lock held.
fn program(core: &Core<MAX>, now: Instant) {
    match core.timer() {
        Some(deadline) => apic::arm(deadline.max(now), now),
        None => apic::disarm(),
    }
}

/// Switch to the next thread if the running one should give way, until
/// no further switch is needed. Interrupts masked and no locks held.
fn schedule(mut cpu: &'static Cpu) {
    loop {
        assert!(
            cpu.preempt.load(Relaxed) == 0,
            "thread switch while holding a lock"
        );
        cpu.resched.store(0, Relaxed);
        let now = clock::now();
        let picked = {
            let mut core = cpu.sched.core.lock();
            let picked = core.pick(now);
            program(&core, now);
            picked.map(|(from, to)| (from, to, core.state(from), core.idle()))
        };
        let Some((from, to, left, idle)) = picked else {
            return;
        };
        let last = cpu.sched.switched.swap(now.nanos(), Relaxed);
        THREADS[from]
            .runtime
            .fetch_add(now.nanos().saturating_sub(last), Relaxed);
        THREADS[to].runs.fetch_add(1, Relaxed);
        if left == State::Ready && from != idle {
            THREADS[from].preempted.fetch_add(1, Relaxed);
        }
        if from == idle {
            // The idle thread stops listening while others run, so its CPU
            // does not look idle to the reports.
            cpu.doorbell().quiet();
        }
        cpu.thread.store(to as u32, Relaxed);
        cpu.sched.previous.store(from as u32, Relaxed);
        // SAFETY: interrupts are masked and `to` is not running anywhere.
        // This CPU took it from its own Core, and its saved pointer came
        // from the completed switch that last put it there. `from` is this
        // thread, so `rsp` is ours to write.
        unsafe { switch_stacks(THREADS[from].rsp.get(), *THREADS[to].rsp.get()) };
        // Back on this thread, perhaps much later.
        cpu = cpus::this();
        finish(cpu);
        if cpu.resched.load(Relaxed) == 0 {
            return;
        }
    }
}

/// Just after a switch, on the new thread: release the thread this CPU
/// left if it exited, then wake whoever waited for it.
fn finish(cpu: &'static Cpu) {
    let from = cpu.sched.previous.load(Relaxed) as usize;
    if !cpu.sched.core.lock().finish(from) {
        return;
    }
    let t = &THREADS[from];
    t.id.store(0, Release);
    let joiner = t.joiner.ring();
    t.kind.store(Kind::Free as u8, Release);
    if let Some(waiter) = joiner {
        wake(waiter as usize);
    }
}

/// Where a new thread begins, on its own stack, with interrupts masked.
extern "C" fn thread_start(slot: u64) -> ! {
    let cpu = cpus::this();
    finish(cpu);
    if cpu.resched.load(Relaxed) != 0 {
        schedule(cpu);
    }
    let t = &THREADS[slot as usize];
    // SAFETY: `prepare` stored a `Body` here before publishing the slot.
    let body = unsafe { core::mem::transmute::<usize, Body>(t.entry.load(Relaxed)) };
    let arg = t.arg.load(Relaxed);
    Local::restore(true);
    body(arg);
    exit()
}

/// End the running thread. Everything it owned has been dropped. The
/// threads it started are asked to stop and pass to its owner, who can
/// still stop or wait for them.
fn exit() -> ! {
    let t = &THREADS[current().expect("exit outside a thread")];
    let (me, heir) = (t.id.load(Relaxed), t.owner.load(Relaxed));
    for (slot, child) in THREADS.iter().enumerate() {
        let id = child.id.load(Acquire);
        // A slot reused meanwhile has another owner and id, so neither
        // store touches the new thread.
        if id != 0
            && child
                .owner
                .compare_exchange(me, heir, AcqRel, Relaxed)
                .is_ok()
        {
            let _ = child.stop.compare_exchange(0, id, AcqRel, Relaxed);
            wake(slot);
        }
    }
    Local::mask();
    let cpu = cpus::this();
    cpu.sched.core.lock().exit();
    schedule(cpu);
    unreachable!("an exited thread resumed")
}

/// Make `slot` ready if it waits, or let its next wait return at once.
/// If it should run now and this thread can be preempted, switch to it
/// before returning. Interrupt handlers may call this.
pub fn wake(slot: usize) {
    let Some(&cpu) = cpus::all().get(THREADS[slot].cpu.load(Relaxed) as usize) else {
        return;
    };
    if !cpu.sched.started() {
        return;
    }
    let here = core::ptr::eq(cpu, cpus::this());
    let urgent = {
        let now = clock::now();
        let mut core = cpu.sched.core.lock();
        let urgent = core.wake(slot, now);
        if here {
            program(&core, now);
        }
        urgent
    };
    if !urgent {
        return;
    }
    cpu.resched.store(1, Release);
    if here {
        preempt_point();
    } else {
        // Interrupt the other CPU whether it halts or runs a thread. It
        // switches on the way out of the wake interrupt.
        cpu.doorbell().ring();
        let _ = apic::wake_cpu(cpu.apic(), || Ok((0, true)));
    }
}

/// For the running thread: sleep until woken. Interrupts masked, no lock
/// held. Without a scheduler, halt until the next interrupt instead.
/// Returns whether the thread actually slept, rather than using a wakeup
/// that had already arrived.
fn block() -> bool {
    let cpu = cpus::this();
    if !cpu.sched.started() {
        // SAFETY: as in realos::wait. STI delays delivery until after HLT.
        unsafe { asm!("sti", "hlt", "cli", options(nostack)) };
        return true;
    }
    assert!(
        cpu.preempt.load(Relaxed) == 0,
        "a thread blocked while holding a lock"
    );
    let sleep = cpu.sched.core.lock().block();
    if sleep {
        schedule(cpu);
    }
    sleep
}

/// Ask for a wakeup of the running thread at `deadline`. A wait arms its
/// own deadline. The hardware test uses this to time an interrupt without
/// disturbing the scheduler's use of the timer. Without a scheduler, arm
/// the timer directly.
pub fn arm(deadline: Instant) {
    let cpu = cpus::this();
    let now = clock::now();
    if !cpu.sched.started() {
        apic::arm(deadline, now);
        return;
    }
    let mut core = cpu.sched.core.lock();
    let me = core.current();
    core.arm(me, deadline);
    program(&core, now);
}

/// Withdraw the running thread's deadline.
pub fn disarm() {
    let cpu = cpus::this();
    if !cpu.sched.started() {
        apic::disarm();
        return;
    }
    let mut core = cpu.sched.core.lock();
    let me = core.current();
    core.disarm(me);
    program(&core, clock::now());
}

/// How a wait ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait<T> {
    /// The awaited value.
    Ready(T),
    /// The deadline passed first.
    Timeout,
    /// The thread was asked to stop. It should return, dropping what it
    /// holds. Every later wait ends the same way at once.
    Stopped,
}

impl<T> Wait<T> {
    pub fn ready(self) -> Option<T> {
        match self {
            Wait::Ready(value) => Some(value),
            Wait::Timeout | Wait::Stopped => None,
        }
    }
}

/// Block the running thread until `ready` gives a value, the clock
/// reaches `deadline` or the thread is asked to stop. `ready` must
/// register for the wakeup it expects before it checks, as with a
/// `Doorbell`. Returns how the wait ended and whether the thread blocked.
/// Call with interrupts enabled.
pub fn wait<T>(deadline: Option<Instant>, ready: impl FnMut() -> Option<T>) -> (Wait<T>, bool) {
    struct Blocking<F> {
        ready: F,
        blocked: bool,
    }
    impl<T, F: FnMut() -> Option<T>> realos::wait::Idle for Blocking<F> {
        type Event = Wait<T>;
        // A stop request is set before the wakeup that delivers it, and
        // that wakeup leaves a permit if it comes before the block, so the
        // next check here sees it.
        fn take(&mut self) -> Option<Wait<T>> {
            if stopping() {
                return Some(Wait::Stopped);
            }
            (self.ready)().map(Wait::Ready)
        }
        fn now(&mut self) -> Instant {
            clock::now()
        }
        fn arm(&mut self, deadline: Instant, _: Instant) {
            arm(deadline);
        }
        fn disarm(&mut self) {
            disarm();
        }
        fn halt(&mut self) {
            self.blocked |= block();
        }
    }
    // Masking and unmasking are compiler barriers for the checks.
    assert!(Local::mask(), "wait with interrupts masked");
    let mut waiter = Blocking {
        ready,
        blocked: false,
    };
    let result = realos::wait::next(&mut waiter, deadline).unwrap_or(Wait::Timeout);
    Local::restore(true);
    // A thread woken meanwhile by this one runs now.
    preempt_point();
    (result, waiter.blocked)
}

/// The timer interrupt: wake threads whose deadlines passed and end a
/// slice that ran out. The switch happens in `interrupt_exit`.
pub fn tick() {
    let cpu = cpus::this();
    if !cpu.sched.started() {
        return;
    }
    let now = clock::now();
    let mut core = cpu.sched.core.lock();
    if core.expire(now) | core.due(now) {
        cpu.resched.store(1, Relaxed);
    }
    program(&core, now);
}

/// The end of every interrupt handler, after acknowledging the interrupt:
/// switch threads if one should run and the interrupted thread holds no
/// lock. The interrupted thread resumes here later.
pub fn interrupt_exit() {
    let cpu = cpus::this();
    if cpu.resched.load(Relaxed) != 0 && cpu.preempt.load(Relaxed) == 0 && cpu.sched.started() {
        schedule(cpu);
    }
}

/// The last lock was released, or a thread was woken. Switch if
/// requested, unless interrupts are masked: then an interrupt handler or
/// the scheduler itself is running, and they switch on their own.
pub fn preempt_point() {
    if !cpus::resched() {
        return;
    }
    if Local::mask() {
        let cpu = cpus::this();
        if cpu.preempt.load(Relaxed) == 0 && cpu.sched.started() {
            schedule(cpu);
        }
        Local::restore(true);
    }
}

/// Whether the running thread has been asked to stop.
pub fn stopping() -> bool {
    current().is_some_and(|slot| {
        let t = &THREADS[slot];
        t.stop.load(Acquire) == t.id.load(Relaxed)
    })
}

/// The idle thread: halt until another thread is ready. An interrupt
/// that wakes one switches to it directly, and this loop resumes when
/// nothing else is ready again.
fn idle_loop(_: u64) {
    let cpu = cpus::this();
    loop {
        Local::mask();
        // Announce before checking, so a thread made ready by another
        // CPU either is found here or rings this CPU awake.
        cpu.doorbell().listen(cpu.number());
        if cpu.sched.core.lock().due(clock::now()) {
            cpu.doorbell().quiet();
            schedule(cpu);
        } else {
            // SAFETY: STI delays interrupts until after HLT, so a wakeup
            // that arrives after the check still ends the halt.
            unsafe { asm!("sti", "hlt", "cli", options(nostack)) };
            cpu.doorbell().quiet();
        }
        Local::restore(true);
    }
}

/// Wait until the thread `id` in `slot` has finished and released its
/// slot, or the clock reaches `limit`.
fn join(slot: usize, id: u64, limit: Instant) -> bool {
    let me = current().expect("join outside a thread") as u32;
    let t = &THREADS[slot];
    // A stale registration left behind can only cause a spurious wakeup,
    // which the wait loop absorbs.
    let (end, _) = wait(Some(limit), || {
        t.joiner.listen(me);
        (t.id.load(Acquire) != id).then_some(())
    });
    end == Wait::Ready(())
}

fn find(id: u64) -> Option<usize> {
    (id != 0).then(|| THREADS.iter().position(|t| t.id.load(Acquire) == id))?
}

/// Ask a thread owned by the running thread to stop, and wait until it
/// has released its stack and everything it held. A wait it is in ends at
/// once. If the running thread is itself asked to stop meanwhile, this
/// returns without waiting further, and the thread's exit repeats the
/// request.
pub fn stop(id: u64) -> Result<(), &'static str> {
    let slot = find(id).ok_or("No such thread. Try threads.")?;
    let t = &THREADS[slot];
    match t.owner.load(Relaxed) {
        0 => return Err("That is a system thread. It cannot be stopped."),
        owner if owner != current_id() => {
            return Err("Only the thread that started it can stop it.");
        }
        _ => {}
    }
    t.stop.store(id, Release);
    wake(slot);
    if join(slot, id, clock::after(STOP_WAIT)) {
        Ok(())
    } else {
        Err("The thread has not stopped yet.")
    }
}

/// Ids of the threads the running thread started, oldest first.
pub fn owned() -> impl Iterator<Item = u64> {
    let me = current_id();
    let mut ids: [u64; MAX] = [0; MAX];
    for (slot, t) in THREADS.iter().enumerate() {
        let id = t.id.load(Acquire);
        if id != 0 && me != 0 && t.owner.load(Relaxed) == me {
            ids[slot] = id;
        }
    }
    ids.sort_unstable();
    ids.into_iter().filter(|&id| id != 0)
}

/// Threads other than the shell and idle threads.
pub fn workers() -> usize {
    THREADS
        .iter()
        .filter(|t| t.id.load(Acquire) != 0 && !matches!(t.kind(), Kind::Shell | Kind::Idle))
        .count()
}

/// The running thread, for a crash report. Takes no locks.
pub fn describe() -> Option<(u64, &'static str)> {
    let t = &THREADS[current()?];
    Some((t.id.load(Relaxed), t.kind().name()))
}

/// The thread whose stack guard contains `address`, for a crash report.
pub fn guard_owner(address: u64) -> Option<u64> {
    let slot = memory::thread_guard(address)?;
    Some(THREADS[slot].id.load(Relaxed))
}

/// The thread whose stack contains `address`, for a crash report.
pub fn stack_owner(address: u64) -> Option<u64> {
    let slot = memory::thread_stack_at(address)?;
    Some(THREADS[slot].id.load(Relaxed))
}

/// The `threads` command.
pub fn report(c: &mut Console) {
    let now = clock::now();
    let used = THREADS.iter().filter(|t| t.id.load(Acquire) != 0).count();
    let _ = writeln!(
        c,
        "Threads      {used} of {MAX} slots    slice {} ms",
        SLICE.as_millis()
    );
    c.text(
        Ink::Dim,
        " ID  CPU  State     CPU time    Runs  Preempted        Work  Name\n",
    );
    for (slot, t) in THREADS.iter().enumerate() {
        let id = t.id.load(Acquire);
        if id == 0 {
            continue;
        }
        let n = t.cpu.load(Relaxed) as usize;
        let Some(&cpu) = cpus::all().get(n) else {
            continue;
        };
        let (state, deadline, idle, running) = {
            let core = cpu.sched.core.lock();
            (
                core.state(slot),
                core.deadline(slot),
                core.idle() == slot,
                core.current() == slot,
            )
        };
        let mut time = t.runtime.load(Relaxed);
        if running {
            time += now.nanos().saturating_sub(cpu.sched.switched.load(Relaxed));
        }
        let state = match state {
            State::Running => "running",
            State::Ready if idle => "idle",
            State::Ready => "ready",
            State::Sleeping if deadline.is_some() => "sleeping",
            State::Sleeping => "waiting",
            State::Exited => "exiting",
            State::Absent => "starting",
        };
        let kind = t.kind();
        let _ = write!(
            c,
            "{id:>3}  {n:>3}  {state:<8} {:>5}.{:03} s  {:>6}  {:>9}  ",
            time / 1_000_000_000,
            time / 1_000_000 % 1000,
            t.runs.load(Relaxed),
            t.preempted.load(Relaxed),
        );
        match kind {
            Kind::Spin | Kind::Nap => {
                let _ = write!(c, "{:>10}", t.work.load(Relaxed));
            }
            _ => {
                let _ = write!(c, "{:>10}", "");
            }
        }
        let _ = writeln!(c, "  {}", kind.name());
    }
}

/// Bytes of scratch memory each test thread holds until it stops, so the
/// heap shows whether stopping released it.
const SCRATCH: usize = 4096;

/// A test thread's buffer and the state of the numbers it writes there.
struct Scratch {
    me: usize,
    bytes: alloc::vec::Vec<u8>,
    x: u64,
}

impl Scratch {
    fn new(seed: u64) -> Option<Scratch> {
        let mut bytes = alloc::vec::Vec::new();
        bytes.try_reserve_exact(SCRATCH).ok()?;
        bytes.resize(SCRATCH, 0);
        Some(Scratch {
            me: current()?,
            bytes,
            x: seed | 1,
        })
    }
    /// Fill the buffer once and count the pass in `work`.
    fn churn(&mut self) {
        for byte in self.bytes.iter_mut() {
            self.x ^= self.x << 13;
            self.x ^= self.x >> 7;
            self.x ^= self.x << 17;
            *byte = self.x as u8;
        }
        core::hint::black_box(&self.bytes);
        THREADS[self.me].work.fetch_add(1, Relaxed);
    }
}

/// A busy thread for `spin`. It never blocks. It fills a buffer of its
/// own over and over until asked to stop.
pub fn spin(seed: u64) {
    let Some(mut scratch) = Scratch::new(seed) else {
        return;
    };
    while !stopping() {
        scratch.churn();
    }
}

/// A thread for `nap` that wakes often. It works for nine tenths of a
/// slice and then sleeps for the rest, until asked to stop. A scheduler
/// that ran every woken thread first for a full slice would give it nine
/// tenths of the CPU beside a busy thread. RealOS gives each the same
/// share. See docs/DESIGN.md#scheduling-policy.
pub fn nap(seed: u64) {
    let Some(mut scratch) = Scratch::new(seed) else {
        return;
    };
    loop {
        let rest = clock::after(SLICE * 9 / 10);
        while clock::now() < rest {
            if stopping() {
                return;
            }
            scratch.churn();
        }
        if wait(Some(clock::after(SLICE / 10)), || None::<()>).0 == Wait::Stopped {
            return;
        }
    }
}

/// A thread for `park`. It holds its buffer and waits with no deadline
/// until asked to stop, which ends the wait.
pub fn park(seed: u64) {
    let Some(_scratch) = Scratch::new(seed) else {
        return;
    };
    while wait(None, || None::<()>).0 != Wait::Stopped {}
}

/// For the crash tests: a thread that writes just below its own stack,
/// or one that tries to sleep while holding a lock.
#[cfg(feature = "fault-tests")]
pub fn fault(memory: &mut Memory, hold_lock: bool) {
    fn overflow(_: u64) {
        let stack = memory::thread_stack(current().unwrap());
        // SAFETY: a deliberate fault in a disposable VM. The push hits the
        // unmapped guard page below this thread's stack.
        unsafe {
            asm!("cli", "mov rsp, {bottom}", "push rax", "ud2",
                 bottom = in(reg) stack.bottom, options(noreturn))
        }
    }
    fn sleep_holding_lock(_: u64) {
        static HELD: crate::sync::Lock<()> = crate::sync::Lock::new("Fault test", ());
        let _held = HELD.lock();
        let _ = wait(None, || None::<()>);
    }
    let body: Body = if hold_lock {
        sleep_holding_lock
    } else {
        overflow
    };
    spawn(memory, Kind::Fault, body, 0).expect("fault thread");
}
