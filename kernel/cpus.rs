//! Processor startup and per-CPU state. See docs/DESIGN.md#processors.
//!
//! Limine starts every other CPU and parks it on Limine's page tables and
//! stack until RealOS writes an entry address. A parked CPU polls, which
//! costs power and, under a hypervisor, host time, so RealOS releases
//! them as soon as its page tables and heap exist. The boot CPU prepares
//! each CPU's stacks, descriptors and block before releasing any, releases
//! all of them through a temporary writable alias of Limine's records,
//! then removes that alias. Released CPUs wait on Limine's page tables
//! until the kernel's page tables are published, which happens only after
//! the alias is gone, so no other CPU's TLB can ever hold it.
//!
//! A released CPU enables its local APIC and halts. Once the boot CPU has
//! a calibrated clock and its own timer, it wakes each CPU with a job that
//! starts that CPU's timer, then checks each with tagged work.
//!
//! Each CPU owns its block. GS holds the block's address from the CPU's
//! first instruction in RealOS. Other CPUs touch only its atomics, its
//! doorbell and its mailbox. Blocks and stacks are never freed, because
//! a CPU may arrive after the boot CPU stopped waiting for it.
use crate::{
    apic, boot, clock, crash,
    descriptors::{self, Stack, Tables},
    hardware::{self, Serial},
    memory::Memory,
    sync::Lock,
    threads,
};
use alloc::{boxed::Box, vec::Vec};
use core::{
    arch::{asm, global_asm},
    fmt::{self, Write},
    mem::offset_of,
    ptr,
    sync::atomic::{
        AtomicPtr, AtomicU8, AtomicU32, AtomicU64, AtomicUsize,
        Ordering::{AcqRel, Acquire, Relaxed, Release},
    },
    time::Duration,
};
use realos::{
    clock::{Counter, Instant, wait_until},
    mailbox::Mailbox,
    stop::Member,
    wait::Doorbell,
};

/// Work for another CPU. It gets that CPU's block and returns one word.
type Job = fn(&'static Cpu) -> u64;

// A released CPU moves from RELEASED to STARTING when it arrives, to
// READY once it can take jobs, then to ONLINE once its timer works, or
// to FAILED. The boot CPU moves one that never arrived to ABANDONED, and
// such a CPU halts if it arrives later.
const RELEASED: u8 = 0;
const STARTING: u8 = 1;
const READY: u8 = 2;
const ONLINE: u8 = 3;
const FAILED: u8 = 4;
const ABANDONED: u8 = 5;

// Bounds that only matter when a CPU misbehaves. A parked CPU polls its
// entry address, so a healthy one arrives within microseconds.
const ARRIVAL: Duration = Duration::from_secs(2);
const TIMER: Duration = Duration::from_secs(1);
const ANSWER: Duration = Duration::from_secs(1);

/// One CPU's state.
#[repr(C, align(64))]
pub struct Cpu {
    // Read through GS and by ap_entry at the offsets checked below.
    this: *const Cpu,
    number: u32,
    apic: AtomicU32,
    stack_top: u64,
    // Changed by this CPU alone, through GS in one instruction, so a
    // thread cannot move between reading the block's address and
    // updating the count. See crate::threads.
    /// Locks held by the running thread. It is not switched out while
    /// any are held.
    pub preempt: AtomicU32,
    /// Nonzero when a thread should run in place of the current one.
    /// Other CPUs may set it.
    pub resched: AtomicU32,
    /// The thread slot running here, or `u32::MAX` before threads start.
    pub thread: AtomicU32,
    pub sched: threads::Sched,
    stacks: [Stack; 5],
    pub stop: Member,
    state: AtomicU8,
    failure: Lock<Option<&'static str>>,
    doorbell: Doorbell,
    mailbox: Mailbox,
    // Senders take turns posting to the mailbox.
    sender: Lock<()>,
    pub timer: AtomicU64,
    pub wakes: AtomicU64,
    // Unused by the boot CPU, whose tables are in the image.
    tables: Tables,
}

// SAFETY: other CPUs read only atomics, locks and fields written before
// the block was published and never again. The owning CPU itself writes
// its GDT's busy bit, which Tables keeps in an UnsafeCell.
unsafe impl Sync for Cpu {}

const _: () = {
    assert!(offset_of!(Cpu, this) == 0);
    assert!(offset_of!(Cpu, number) == 8);
    assert!(offset_of!(Cpu, stack_top) == 16);
    assert!(offset_of!(Cpu, preempt) == PREEMPT);
    assert!(offset_of!(Cpu, resched) == RESCHED);
    assert!(offset_of!(Cpu, thread) == THREAD);
};
const PREEMPT: usize = 24;
const RESCHED: usize = 28;
const THREAD: usize = 32;

impl Cpu {
    const fn new(this: *const Cpu, number: u32, state: u8) -> Cpu {
        Cpu {
            this,
            number,
            apic: AtomicU32::new(0),
            stack_top: 0,
            preempt: AtomicU32::new(0),
            resched: AtomicU32::new(0),
            thread: AtomicU32::new(u32::MAX),
            sched: threads::Sched::new(),
            stacks: [Stack::NONE; 5],
            stop: Member::new(),
            state: AtomicU8::new(state),
            failure: Lock::new("CPU failure", None),
            doorbell: Doorbell::new(),
            mailbox: Mailbox::new(),
            sender: Lock::new("CPU mailbox", ()),
            timer: AtomicU64::new(0),
            wakes: AtomicU64::new(0),
            tables: Tables::empty(),
        }
    }

    /// A released CPU's block, with its stacks and descriptors.
    fn prepare(number: u32, apic: u32, stacks: [Stack; 5]) -> &'static Cpu {
        let cpu = Box::leak(Box::new(Cpu::new(ptr::null(), number, RELEASED)));
        cpu.apic = AtomicU32::new(apic);
        cpu.stack_top = stacks[0].top;
        cpu.stacks = stacks;
        cpu.tables.prepare(&stacks);
        // Derive GS's self pointer at the final address, after the
        // exclusive initialization of the block and its tables.
        cpu.this = &raw const *cpu;
        cpu
    }

    pub fn number(&self) -> u32 {
        self.number
    }

    pub fn apic(&self) -> u32 {
        self.apic.load(Relaxed)
    }

    /// Its own stacks: the kernel stack, then IST 1 to 4.
    pub fn stacks(&self) -> [Stack; 5] {
        if self.number == 0 {
            let [kernel, double, page, nmi, machine, _] = descriptors::stacks();
            [kernel, double, page, nmi, machine]
        } else {
            self.stacks
        }
    }

    fn state(&self) -> u8 {
        self.state.load(Acquire)
    }

    pub fn online(&self) -> bool {
        self.state() == ONLINE
    }

    /// Running RealOS's idle loop, which takes jobs.
    fn ready(&self) -> bool {
        matches!(self.state(), READY | ONLINE)
    }

    /// Halted, or about to halt, until a job arrives.
    pub fn idle(&self) -> bool {
        self.ready() && self.doorbell.listening()
    }

    /// Announces that this CPU may halt, for whoever gives it work.
    pub fn doorbell(&self) -> &Doorbell {
        &self.doorbell
    }
}

/// The boot CPU's block. irq.S loads its address into GS first thing.
#[unsafe(no_mangle)]
static BOOT_CPU: Cpu = Cpu::new(&raw const BOOT_CPU, 0, ONLINE);

/// The CPU running this code.
pub fn this() -> &'static Cpu {
    let cpu: *const Cpu;
    // SAFETY: GS holds this CPU's block from its first instruction in
    // RealOS, and blocks are never freed or moved.
    unsafe {
        asm!("mov {}, gs:[0]", out(reg) cpu, options(nostack, readonly, preserves_flags));
        &*cpu
    }
}

/// This CPU's number. The boot CPU is 0.
pub fn number() -> u32 {
    let number: u32;
    // SAFETY: as in `this`.
    unsafe {
        asm!("mov {:e}, gs:[8]", out(reg) number, options(nostack, readonly, preserves_flags));
    }
    number
}

/// Hold off thread switches on this CPU. One instruction, so the thread
/// cannot move to another CPU between finding the count and raising it.
/// Without `nomem`, it is a compiler barrier.
pub fn disable_preemption() {
    // SAFETY: GS holds this CPU's block, whose count sits at PREEMPT.
    // Only this CPU changes it, and interrupts restore what they change.
    unsafe { asm!("inc dword ptr gs:[{}]", const PREEMPT, options(nostack)) }
}

/// Undo one `disable_preemption`. Returns true if that was the last and
/// a switch is waiting. The caller then calls threads::preempt_point.
pub fn enable_preemption() -> bool {
    let waiting: u32;
    // SAFETY: as in `disable_preemption`. Read the request after the
    // count drops: once it is zero, an interrupt switches by itself.
    unsafe {
        asm!(
            "dec dword ptr gs:[{p}]",
            "mov {w:e}, 0",
            "jnz 2f",
            "mov {w:e}, gs:[{r}]",
            "2:",
            p = const PREEMPT,
            r = const RESCHED,
            w = out(reg) waiting,
            options(nostack),
        )
    }
    waiting != 0
}

/// Whether a switch was requested on this CPU.
pub fn resched() -> bool {
    let waiting: u32;
    // SAFETY: as in `number`.
    unsafe {
        asm!("mov {:e}, gs:[{}]", out(reg) waiting, const RESCHED, options(nostack, readonly, preserves_flags));
    }
    waiting != 0
}

/// The thread slot running on this CPU, or `u32::MAX` before threads.
pub fn thread() -> u32 {
    let slot: u32;
    // SAFETY: as in `number`.
    unsafe {
        asm!("mov {:e}, gs:[{}]", out(reg) slot, const THREAD, options(nostack, readonly, preserves_flags));
    }
    slot
}

// Every prepared CPU by number, published once before any is released.
static LIST: AtomicPtr<&'static Cpu> = AtomicPtr::new(ptr::null_mut());
static COUNT: AtomicUsize = AtomicUsize::new(0);
static ALONE: [&Cpu; 1] = [&BOOT_CPU];

/// Every CPU RealOS prepared, by number. The crash reporter reads this
/// without locks.
pub fn all() -> &'static [&'static Cpu] {
    match COUNT.load(Acquire) {
        0 => &ALONE,
        // SAFETY: published once from a leaked slice of this length.
        n => unsafe { core::slice::from_raw_parts(LIST.load(Relaxed), n) },
    }
}

/// CPUs running kernel code: the boot CPU and every other online CPU.
pub fn online() -> usize {
    all().iter().filter(|c| c.online()).count()
}

// The kernel's page tables, published after the release alias is gone.
static KERNEL_ROOT: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" {
    fn ap_entry(entry: &limine::mp::Cpu) -> !;
}

// Limine jumps here with its own page tables and stack, interrupts
// masked and RDI pointing at the CPU's record. Set GS first so a fault
// after the switch finds this CPU's block. Use no stack until the switch,
// because the kernel maps Limine's stacks read-only.
global_asm!(
    ".global ap_entry",
    "ap_entry:",
    "cli",
    "cld",
    "mov rbx, [rdi + {extra}]",
    "mov ecx, 0xc0000101",
    "mov eax, ebx",
    "mov rdx, rbx",
    "shr rdx, 32",
    "wrmsr",
    "2:",
    "pause",
    "mov rax, [rip + {root}]",
    "test rax, rax",
    "jz 2b",
    // Match the boot CPU's switch. Base revision 4 does not guarantee
    // CR4.PGE is clear. Invalidate global loader translations too.
    "mov rcx, cr4",
    "mov rdx, rcx",
    "and rdx, -129",
    "mov cr4, rdx",
    "mov cr3, rax",
    "mov cr4, rcx",
    "mov rsp, [rbx + {stack}]",
    "xor ebp, ebp",
    "mov rdi, rbx",
    "call {main}",
    "ud2",
    extra = const offset_of!(limine::mp::Cpu, extra),
    root = sym KERNEL_ROOT,
    stack = const offset_of!(Cpu, stack_top),
    main = sym ap_main,
);

extern "C" fn ap_main(cpu: &'static Cpu) -> ! {
    // Late arrivals stay out: the boot CPU no longer counts on them.
    if cpu
        .state
        .compare_exchange(RELEASED, STARTING, AcqRel, Acquire)
        .is_err()
    {
        hardware::halt()
    }
    // SAFETY: this CPU's own tables, prepared before release, with
    // interrupts masked. Nothing before this used a gate.
    unsafe { descriptors::load_cpu(&cpu.tables) };
    // From here an NMI reaches the crash path, so join the stop protocol.
    if !crash::join(cpu) {
        crash::stop_this_cpu()
    }
    // The clock may not be calibrated yet, so take no time here.
    let ready = apic::enable_cpu().and_then(|()| match apic::id() {
        Some(id) if id == cpu.apic() => Ok(()),
        _ => Err("APIC ID differs from Limine's"),
    });
    if let Err(reason) = ready {
        fail(cpu, reason);
        hardware::halt()
    }
    cpu.state.store(READY, Release);
    idle(cpu)
}

fn fail(cpu: &Cpu, reason: &'static str) {
    *cpu.failure.lock() = Some(reason);
    cpu.state.store(FAILED, Release);
    let _ = writeln!(Serial, "[smp] CPU {} failed: {reason}", cpu.number);
}

/// The first job of a released CPU: start its timer and check that it
/// interrupts, as the boot CPU checks its own. Returns 0 on success.
fn start(cpu: &'static Cpu) -> u64 {
    match start_timer(cpu) {
        Ok(()) => 0,
        Err(reason) => {
            fail(cpu, reason);
            1
        }
    }
}

// Until we have checked the TSCs, never feed another CPU's raw clock
// into the system-wide monotonic maximum or use the boot CPU's epoch.
fn local_counter() -> Counter {
    Counter {
        base: clock::tsc(),
        rate: clock::rate().expect("calibrated before CPU startup"),
    }
}

/// Jobs run with interrupts enabled. A stalled TSC fails this CPU only.
fn start_timer(cpu: &Cpu) -> Result<(), &'static str> {
    apic::start_timer()?;
    #[cfg(feature = "fault-tests")]
    if cpu.number == 2 && boot::option("cpu-failures") {
        apic::silence();
    }
    for _ in 0..2 {
        let before = cpu.timer.load(Relaxed);
        let delay = Duration::from_millis(1);
        let local = local_counter();
        apic::arm_after(delay, || local.reading_at(Instant::default() + delay));
        let fired = wait_until(
            || local.instant(clock::tsc()),
            Instant::default() + TIMER,
            || cpu.timer.load(Relaxed) > before,
        );
        apic::disarm();
        if !fired? {
            return Err("no local timer interrupt");
        }
    }
    Ok(())
}

/// The wait primitives of an idle CPU. Its doorbell replaces masking as
/// the guard against lost wakeups, because the boot CPU posts its jobs.
struct Idle(&'static Cpu);
impl realos::wait::Idle for Idle {
    type Event = (u64, usize);
    fn take(&mut self) -> Option<(u64, usize)> {
        self.0.doorbell.listen(self.0.number);
        let job = self.0.mailbox.take();
        if job.is_some() {
            self.0.doorbell.quiet();
        }
        job
    }
    fn now(&mut self) -> Instant {
        clock::now()
    }
    fn arm(&mut self, deadline: Instant, now: Instant) {
        apic::arm(deadline, now);
    }
    fn disarm(&mut self) {
        apic::disarm();
    }
    fn halt(&mut self) {
        // SAFETY: as in hardware::BootCpu. STI holds interrupts off until
        // after HLT, so a wakeup sent after the check still ends the halt.
        unsafe { asm!("sti", "hlt", "cli", options(nostack)) }
    }
}

fn idle(cpu: &'static Cpu) -> ! {
    loop {
        // No deadline, so no timer: only a job's IPI wakes this CPU.
        if let Some((ticket, job)) = realos::wait::next(&mut Idle(cpu), None) {
            // SAFETY: `post` is the only writer of jobs, each a Job.
            let job = unsafe { core::mem::transmute::<usize, Job>(job) };
            // SAFETY: the IDT and this CPU's TSS are loaded. Only the local
            // timer and wakeups reach this CPU. Jobs run with interrupts
            // enabled.
            unsafe { asm!("sti", options(nostack)) };
            let result = job(cpu);
            unsafe { asm!("cli", options(nostack)) };
            cpu.mailbox.finish(ticket, result);
        }
    }
}

/// Ask another CPU to run `job`. Returns a ticket for `collect`. Wakes
/// the CPU with an IPI if it may be halted.
fn post(cpu: &Cpu, job: Job) -> Result<u64, &'static str> {
    if !cpu.ready() || cpu.number == number() {
        return Err("CPU not available");
    }
    let _turn = cpu.sender.lock();
    apic::wake_cpu(cpu.apic(), || {
        let ticket = cpu.mailbox.post(job as usize).ok_or("CPU busy")?;
        Ok((ticket, cpu.doorbell.ring().is_some()))
    })
}

/// The result of a posted job, or an error once the clock reaches `limit`.
fn collect(cpu: &Cpu, ticket: u64, limit: Instant) -> Result<u64, &'static str> {
    let mut result = None;
    wait_until(clock::now, limit, || {
        result = cpu.mailbox.result(ticket);
        result.is_some()
    })?;
    result.ok_or("no answer")
}

/// Sum one count per online CPU, including this CPU. Even on error
/// collect the remaining tickets before reusing any shared test state.
/// Only the boot CPU dispatches jobs, and the online set is fixed here.
fn everywhere(job: Job) -> Result<u64, &'static str> {
    let others: Vec<_> = all()
        .iter()
        .filter(|c| c.online() && c.number != number())
        .map(|c| (*c, post(c, job)))
        .collect();
    let mut total = Ok(job(this()));
    let limit = clock::after(ANSWER * 4);
    for (cpu, ticket) in others {
        let count = ticket.and_then(|t| collect(cpu, t, limit));
        total = total.and_then(|sum| count.map(|n| sum + n));
    }
    total
}

/// Release every CPU Limine parked into RealOS's idle loop, as soon as
/// the kernel's page tables and heap exist. The hardware report, the
/// keyboard check and the PIC diagnostic path never call this, so their
/// CPUs stay parked by Limine.
pub fn release(memory: &mut Memory) {
    boot::enter(boot::Stage::Release);
    let Some(mp) = boot::processors() else {
        let _ = writeln!(Serial, "[smp] no multiprocessor response");
        return;
    };
    let bsp = mp.bsp_lapic_id();
    BOOT_CPU.apic.store(bsp, Relaxed);
    if !crash::join(&BOOT_CPU) {
        crash::stop_this_cpu()
    }
    let parked: Vec<&limine::mp::Cpu> = mp
        .cpus()
        .iter()
        .copied()
        .filter(|c| c.lapic_id != bsp)
        .collect();
    if parked.is_empty() {
        let _ = writeln!(Serial, "[smp] the boot CPU is the only one");
        return;
    }
    let refusal = match apic::map_local(memory) {
        Err(e) => Some(e),
        Ok(()) if apic::id() != Some(bsp) => Some("boot CPU APIC ID differs from Limine's"),
        Ok(()) if apic::x2() != mp.flags().contains(limine::mp::ResponseFlags::X2APIC) => {
            Some("APIC mode differs from Limine's")
        }
        Ok(()) => None,
    };
    if let Some(reason) = refusal {
        let _ = writeln!(Serial, "[smp] {} CPUs stay parked: {reason}", parked.len());
        return;
    }
    // Prepare every CPU before releasing any.
    let mut list: Vec<&'static Cpu> = Vec::with_capacity(parked.len() + 1);
    list.push(&BOOT_CPU);
    for entry in &parked {
        let number = list.len();
        match memory.map_cpu(number) {
            Ok(stacks) => list.push(Cpu::prepare(number as u32, entry.lapic_id, stacks)),
            Err(e) => {
                let _ = writeln!(Serial, "[smp] CPU {number} not prepared: {e}");
                break;
            }
        }
    }
    let list: &'static [&'static Cpu] = list.leak();
    LIST.store(list.as_ptr().cast_mut(), Relaxed);
    COUNT.store(list.len(), Release);
    let records: Vec<u64> = parked[..list.len() - 1]
        .iter()
        .map(|e| ptr::from_ref(*e) as u64)
        .collect();
    let released = memory.write_loader(&records, |aliases| {
        for (&alias, cpu) in aliases.iter().zip(&list[1..]) {
            // SAFETY: a writable alias of this CPU's Limine record, mapped
            // for this call only. The protocol lets RealOS write the extra
            // argument and then, last, the entry address.
            let record =
                unsafe { &*ptr::with_exposed_provenance::<limine::mp::Cpu>(alias as usize) };
            record.extra.store(ptr::from_ref(*cpu) as u64, Relaxed);
            record.goto_address.write(ap_entry);
        }
    });
    if let Err(e) = released {
        let _ = writeln!(Serial, "[smp] release failed: {e}");
        for cpu in &list[1..] {
            cpu.state.store(ABANDONED, Release);
        }
        return;
    }
    KERNEL_ROOT.store(memory.root(), Release);
    let _ = writeln!(Serial, "[smp] released {} CPUs", list.len() - 1);
}

/// Bring the released CPUs online once the boot CPU's clock and timer
/// work. On the PIC path they stay halted.
pub fn bring_up() {
    boot::enter(boot::Stage::Processors);
    let list = all();
    if list.len() == 1 {
        return;
    }
    if apic::wake().is_none() {
        let _ = writeln!(
            Serial,
            "[smp] {} released CPUs stay halted: the PIC path runs one CPU",
            list.len() - 1
        );
        return;
    }
    let limit = clock::after(ARRIVAL);
    for cpu in &list[1..] {
        let _ = wait_until(clock::now, limit, || cpu.state() >= READY);
        let n = cpu.number;
        if cpu
            .state
            .compare_exchange(RELEASED, ABANDONED, AcqRel, Acquire)
            .is_ok()
        {
            let _ = writeln!(Serial, "[smp] CPU {n} never arrived");
        } else if cpu.state() == STARTING {
            let _ = writeln!(Serial, "[smp] CPU {n} still starting");
        }
    }
    // Each was halted since its release. Its first job's IPI wakes it.
    for cpu in &list[1..] {
        if cpu.state() != READY {
            continue;
        }
        // Only the boot CPU admits a processor. A late timer result
        // cannot change the online set after the checks have begun.
        match post(cpu, start).and_then(|t| collect(cpu, t, clock::after(ANSWER * 3))) {
            Ok(0) => match check(cpu) {
                Ok(()) => {
                    cpu.state.store(ONLINE, Release);
                    let _ = writeln!(
                        Serial,
                        "[smp] CPU {} APIC {}: tagged work done after an IPI woke it",
                        cpu.number,
                        cpu.apic()
                    );
                }
                Err(e) => fail(cpu, e),
            },
            Ok(_) => {} // The CPU recorded its own timer failure.
            Err(e) => fail(cpu, e),
        }
    }
    if online() > 1 {
        let agreement = agree_everywhere();
        let _ = writeln!(Serial, "[smp] {agreement}");
    }
    let idle = list.iter().filter(|c| c.idle()).count();
    let started = boot::processors().map_or(1, |mp| mp.cpus().len());
    let _ = writeln!(
        Serial,
        "[smp] {} of {started} started CPUs online, {idle} idle",
        online()
    );
}

/// This CPU's number and local APIC ID, read from the hardware.
fn identify(_: &'static Cpu) -> u64 {
    (u64::from(number()) << 32) | u64::from(apic::id().unwrap_or(u32::MAX))
}

/// Check that an idle CPU wakes on an IPI and runs work tagged with its
/// own number and APIC ID.
fn check(cpu: &Cpu) -> Result<(), &'static str> {
    if !wait_until(clock::now, clock::after(ANSWER), || cpu.idle())? {
        return Err("CPU never idle");
    }
    let wakes = cpu.wakes.load(Acquire);
    let expected = (u64::from(cpu.number) << 32) | u64::from(cpu.apic());
    let ticket = post(cpu, identify)?;
    if collect(cpu, ticket, clock::after(ANSWER))? != expected {
        return Err("wrong CPU tag");
    }
    // The wakeup's handler may still be running after the job finished.
    if !wait_until(clock::now, clock::after(ANSWER), || {
        cpu.wakes.load(Acquire) > wakes
    })? {
        return Err("no wakeup interrupt");
    }
    Ok(())
}

// Clock agreement, as Linux's check_tsc_warp in arch/x86/kernel/tsc_sync.c
// (v6.18): CPUs take turns under one lock, each reading the TSC and
// comparing it with the last reading any CPU took. A reading below it
// means a TSC behind another CPU's.
#[derive(Clone, Copy, Default)]
struct Agreement {
    cpus: usize,
    last: u64,
    holder: u32,
    readings: u64,
    handoffs: u64,
    behind: u64,
    error: Option<&'static str>,
}
static AGREEMENT: Lock<Agreement> = Lock::new(
    "Clock agreement",
    Agreement {
        cpus: 0,
        last: 0,
        holder: 0,
        readings: 0,
        handoffs: 0,
        behind: 0,
        error: None,
    },
);
// Linux allows 20 ms for the first CPU of a package. All CPUs here share
// one run.
const AGREE: Duration = Duration::from_millis(20);

// Who took the last reading. The kernel's lock is not fair, so a CPU
// that just read lets another take a turn first, briefly.
static LAST_READER: AtomicU32 = AtomicU32::new(u32::MAX);

fn agree(_: &'static Cpu) -> u64 {
    let me = number();
    #[cfg(feature = "fault-tests")]
    if me == 3 && boot::option("clock-check") {
        return 0;
    }
    let local = local_counter();
    let mut sampled = false;
    let mut paired = false;
    let sample = || {
        for _ in 0..1000 {
            if LAST_READER.load(Relaxed) != me {
                break;
            }
            core::hint::spin_loop();
        }
        let mut a = AGREEMENT.lock();
        // Serialize after taking the lock. Count this CPU only once it
        // has sampled on both sides of another CPU's reading.
        let now = clock::tsc();
        if a.readings > 0 && a.holder != me {
            a.handoffs += 1;
            paired |= sampled;
        }
        a.behind = a.behind.max(a.last.saturating_sub(now));
        a.last = now;
        a.holder = me;
        a.readings += 1;
        sampled = true;
        LAST_READER.store(me, Relaxed);
        local.instant(now)
    };
    // Each CPU measures its own interval. A skewed counter cannot skip
    // the test or extend it by the skew. wait_until also detects stalls.
    let ran = wait_until(sample, Instant::default() + AGREE, || false);
    u64::from(ran.is_ok() && paired)
}

fn agree_everywhere() -> Agreement {
    // A timed-out job may still be writing to the previous run.
    if all().iter().any(|c| c.online() && c.mailbox.busy()) {
        return Agreement {
            error: Some("CPU busy"),
            ..Agreement::default()
        };
    }
    *AGREEMENT.lock() = Agreement::default();
    LAST_READER.store(u32::MAX, Relaxed);
    let outcome = everywhere(agree);
    let mut result = *AGREEMENT.lock();
    result.cpus = online();
    result.error = match outcome {
        Ok(n) if n == result.cpus as u64 => None,
        Ok(_) => Some("missing cross-CPU samples"),
        Err(e) => Some(e),
    };
    result
}

impl fmt::Display for Agreement {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if let Some(e) = self.error {
            return write!(f, "clock check incomplete: {e}");
        }
        if self.behind > 0 {
            write!(f, "TSC behind by up to {} counts", self.behind)?;
        } else {
            write!(f, "TSC agrees")?;
        }
        write!(
            f,
            " across {} CPUs, {} readings, {} handoffs",
            self.cpus, self.readings, self.handoffs
        )
    }
}

pub fn state_name(cpu: &Cpu) -> &'static str {
    match cpu.state() {
        ONLINE if cpu.number == number() => "this CPU",
        ONLINE if cpu.doorbell.listening() => "idle",
        ONLINE => "busy",
        READY => "halted, not started",
        FAILED => cpu.failure.lock().unwrap_or("failed"),
        ABANDONED => "never arrived",
        _ => "starting",
    }
}

/// The `cpus` command: how many CPUs ACPI enables, Limine started and
/// RealOS runs, then each CPU's state.
pub fn report(c: &mut crate::console::Console, machine: &crate::platform::Discovery) {
    use crate::console::Ink;
    let enabled = machine.as_ref().map_or(0, |p| p.processors);
    let started = boot::processors().map_or(1, |mp| mp.cpus().len());
    let idle = all().iter().filter(|c| c.idle()).count();
    let _ = writeln!(
        c,
        "Processors   {enabled} enabled in ACPI, {started} started, {} online, {idle} idle",
        online()
    );
    c.text(Ink::Dim, "CPU  APIC  Timer IRQs  Wakeups  Jobs  State\n");
    for cpu in all() {
        let _ = writeln!(
            c,
            "{:>3}  {:>4}  {:>10}  {:>7}  {:>4}  {}",
            cpu.number,
            cpu.apic(),
            cpu.timer.load(Relaxed),
            cpu.wakes.load(Relaxed),
            cpu.mailbox.finished(),
            state_name(cpu)
        );
    }
    if started > all().len() {
        c.styled(
            Ink::Dim,
            format_args!("{} more stay parked by Limine.\n", started - all().len()),
        );
    }
}

// Sharing checks on real CPUs, like the host tests in src/lock.rs.
const INCREMENTS: u64 = 20_000;
const STEPS: u64 = 5_000;
static COUNTER: Lock<u64> = Lock::new("Shared counter", 0);

fn contend(_: &'static Cpu) -> u64 {
    for _ in 0..INCREMENTS {
        let mut held = COUNTER.lock();
        let seen = *held;
        core::hint::spin_loop();
        *held = seen + 1;
    }
    0
}

// Allocate and free blocks of random sizes, each filled with this CPU's
// number, and check every byte before freeing it.
fn allocate(_: &'static Cpu) -> u64 {
    let me = number() as u8;
    let mut seed = 0x9e37_79b9_7f4a_7c15u64.wrapping_mul(u64::from(me) + 1);
    let mut next = |n: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n) as usize
    };
    let mut live: Vec<Vec<u8>> = Vec::new();
    #[cfg(feature = "fault-tests")]
    let mut inject = matches!(me, 0 | 2) && boot::option("heap-check");
    let mut overwritten = 0;
    let mut check = |block: Vec<u8>| {
        if block.iter().any(|&b| b != me) {
            overwritten += 1;
        }
    };
    for _ in 0..STEPS {
        if live.len() < 16 && next(2) == 0 {
            live.push(alloc::vec![me; 1 + next(512)]);
            // Damage one owned block per selected CPU in a disposable VM.
            #[cfg(feature = "fault-tests")]
            if inject {
                live.last_mut().unwrap()[0] ^= 1;
                inject = false;
            }
        } else if !live.is_empty() {
            let index = next(live.len() as u64);
            check(live.swap_remove(index));
        }
    }
    live.into_iter().for_each(check);
    overwritten
}

const WAKE_ROUNDS: u64 = 100;

/// The same checks feed the detailed command and the hardware test.
pub fn sharing(mut row: impl FnMut(&str, bool, fmt::Arguments<'_>)) -> Result<(), &'static str> {
    let n = online();
    if n < 2 {
        return Err("Only one CPU is running RealOS.");
    }
    if all().iter().any(|c| c.online() && c.mailbox.busy()) {
        return Err("Previous CPU work is still running. Try again.");
    }
    *COUNTER.lock() = 0;
    let lock = everywhere(contend);
    let total = *COUNTER.lock();
    match lock {
        Ok(_) => row(
            "Lock",
            total == n as u64 * INCREMENTS,
            format_args!("{n} CPUs x {INCREMENTS} increments, total {total}"),
        ),
        Err(e) => row("Lock", false, format_args!("incomplete: {e}")),
    }
    let used = || crate::heap::usage().expect("heap initialized").0;
    let before = used();
    let heap = everywhere(allocate);
    let after = used();
    match heap {
        Ok(0) if before == after => row(
            "Heap",
            true,
            format_args!("{n} CPUs x {STEPS} steps, no block overwritten, all freed"),
        ),
        Ok(errors) => row(
            "Heap",
            false,
            format_args!("{errors} overwritten blocks, {before} -> {after} bytes used"),
        ),
        Err(e) => row("Heap", false, format_args!("incomplete: {e}")),
    }
    let agreement = agree_everywhere();
    row(
        "Clock",
        agreement.error.is_none() && agreement.behind == 0 && agreement.handoffs > 0,
        format_args!("{agreement}"),
    );
    let mut verified = 0;
    let mut first_error = None;
    for cpu in all().iter().filter(|c| c.online() && c.number != number()) {
        for _ in 0..WAKE_ROUNDS {
            if let Err(e) = check(cpu) {
                first_error.get_or_insert((cpu.number, e));
                break;
            }
            verified += 1;
        }
    }
    let expected = (n as u64 - 1) * WAKE_ROUNDS;
    match first_error {
        Some((cpu, e)) => row(
            "Wakeups",
            false,
            format_args!("{verified} of {expected} verified. CPU {cpu}: {e}"),
        ),
        None => row(
            "Wakeups",
            verified == expected,
            format_args!("{verified} of {expected} jobs answered with an IPI wakeup"),
        ),
    }
    Ok(())
}

/// The `cpus test` command: sharing checks across every online CPU.
pub fn test(c: &mut crate::console::Console) {
    use crate::console::Ink;
    let n = online();
    let started = boot::processors().map_or(1, |mp| mp.cpus().len());
    if n > 1 && n < started {
        c.styled(
            Ink::Error,
            format_args!(
                "Testing {n} online CPUs. {} offline. Run cpus for details.\n",
                started - n
            ),
        );
    }
    let mut passed = true;
    let ran = sharing(|label, ok, detail| {
        passed &= ok;
        c.styled(
            if ok { Ink::Plain } else { Ink::Error },
            format_args!("{label:<13}{detail}\n"),
        );
    });
    if let Err(e) = ran {
        c.styled(Ink::Error, format_args!("{e}\n"));
    } else if passed {
        c.text(Ink::Prompt, "Sharing checks passed.\n");
    } else {
        c.text(Ink::Error, "Sharing checks failed.\n");
    }
}

/// For a crash test: make the last online CPU panic.
#[cfg(feature = "fault-tests")]
pub fn fail_elsewhere() {
    fn fail(_: &'static Cpu) -> u64 {
        panic!("Diagnostic test panic on another CPU")
    }
    if let Some(cpu) = all().iter().rev().find(|c| c.online() && c.number != 0) {
        let _ = post(cpu, fail);
    }
}
