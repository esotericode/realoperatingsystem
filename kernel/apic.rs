//! x86 interrupt delivery. Intel SDM vol. 3, APIC and x2APIC chapters,
//! including "APIC Timer", "TSC-Deadline Mode" and "Issuing
//! Interprocessor Interrupts". I/O APIC selector/data and redirection
//! register layout follow Intel 82093AA sections 3.1 and 3.2. See
//! docs/DESIGN.md#interrupt-delivery.
//!
//! The boot CPU chooses the mode and the timer. Every CPU's local APIC
//! sits at the same address or MSRs and answers for that CPU alone, so
//! each CPU programs its own. Limine puts every CPU in the same mode.
//!
//! Vectors: 32 and 33 for ISA IRQs 0 and 1 through either controller,
//! 39 for the PIC's spurious IRQ 7, 0xf0 for the local timer, 0xf1 for
//! a wakeup from another CPU and 0xff for the local APIC's spurious
//! interrupt.
use crate::{clock, memory::Memory};
use core::{
    arch::{asm, x86_64::__cpuid},
    fmt, ptr,
    sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering},
    time::Duration,
};
use realos::{
    acpi::{Platform, Route},
    clock::{Instant, Interval},
    timer::{self, Countdown},
};

// 0 uses PIC; 1 selects x2APIC MSRs; otherwise an xAPIC virtual base.
const X2: usize = 1;
static LOCAL: AtomicUsize = AtomicUsize::new(0);
// How to reach each CPU's own local APIC, in the same encoding, once
// mapped. Set before other CPUs are released and before routing, which
// may still fall back to the PIC.
static ACCESS: AtomicUsize = AtomicUsize::new(0);

pub const TIMER_VECTOR: u8 = 0xf0;
pub const WAKE_VECTOR: u8 = 0xf1;

pub fn name() -> &'static str {
    match LOCAL.load(Ordering::Acquire) {
        0 => "8259 PIC",
        X2 => "x2APIC + I/O APIC",
        _ => "xAPIC + I/O APIC",
    }
}

fn rdmsr(id: u32) -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: module-private. Only use architectural MSRs after checking
    // the corresponding CPU capabilities and current APIC mode.
    unsafe {
        asm!("rdmsr", in("ecx")id,out("eax")low,out("edx")high,options(nostack,preserves_flags));
    }
    u64::from(low) | (u64::from(high) << 32)
}

/// SAFETY: module-private, like rdmsr. Writes x2APIC registers and
/// IA32_TSC_DEADLINE only after checking that the mode or feature exists.
unsafe fn wrmsr(id: u32, value: u64) {
    unsafe {
        asm!("wrmsr", in("ecx") id, in("eax") value as u32, in("edx") (value >> 32) as u32,
            options(nostack, preserves_flags));
    }
}

// Local APIC register offsets. x2APIC MSR 0x800 + offset / 16.
const ID: usize = 0x20;
const TPR: usize = 0x80;
const EOI: usize = 0xb0;
const SVR: usize = 0xf0;
const ICR_LOW: usize = 0x300;
const ICR_HIGH: usize = 0x310;
const LINT0: usize = 0x350;
const LINT1: usize = 0x360;
const LVT_TIMER: usize = 0x320;
const INITIAL_COUNT: usize = 0x380;
const CURRENT_COUNT: usize = 0x390;
const DIVIDE: usize = 0x3e0;
const MASK: u32 = 1 << 16;
// LVT timer mode, bits 18:17. One-shot is 00.
const TSC_DEADLINE_MODE: u32 = 0b10 << 17;
// Divide configuration bits 3, 1 and 0: 0b0011 divides by 16, as Linux does.
const DIVIDE_BY_16: u32 = 0b0011;
const IA32_TSC_DEADLINE: u32 = 0x6e0;

#[derive(Clone, Copy)]
struct Local(usize);
impl Local {
    /// The local APIC that routes interrupts, on the APIC path.
    fn current() -> Option<Local> {
        match LOCAL.load(Ordering::Acquire) {
            0 => None,
            base => Some(Local(base)),
        }
    }
    /// This CPU's local APIC, routing or not.
    fn access() -> Option<Local> {
        match ACCESS.load(Ordering::Acquire) {
            0 => None,
            base => Some(Local(base)),
        }
    }
    // SAFETY: non-X2 bases are mapped UC pages kept for the whole boot.
    // Register offsets are aligned constants from the local APIC layout.
    fn read(self, offset: usize) -> u32 {
        if self.0 == X2 {
            rdmsr(0x800 + (offset >> 4) as u32) as u32
        } else {
            unsafe { ptr::with_exposed_provenance::<u32>(self.0 + offset).read_volatile() }
        }
    }
    fn write(self, offset: usize, value: u32) {
        if self.0 == X2 {
            // SAFETY: only writable x2APIC registers, high word always 0.
            unsafe { wrmsr(0x800 + (offset >> 4) as u32, value.into()) }
        } else {
            unsafe {
                ptr::with_exposed_provenance_mut::<u32>(self.0 + offset).write_volatile(value);
            }
        }
    }
}

/// Reach the local APICs in the mode Limine left them, mapping the
/// xAPIC page if needed. Every CPU uses the same base. Call once on the
/// boot CPU, before releasing other CPUs or routing interrupts.
pub fn map_local(memory: &mut Memory) -> Result<(), &'static str> {
    if ACCESS.load(Ordering::Acquire) != 0 {
        return Ok(());
    }
    let features = __cpuid(1);
    if features.edx & ((1 << 5) | (1 << 9)) != (1 << 5) | (1 << 9) {
        return Err("no local APIC or MSRs");
    }
    let base = rdmsr(0x1b);
    if base & (1 << 11) == 0 {
        return Err("local APIC disabled");
    }
    let access = if base & (1 << 10) != 0 {
        if features.ecx & (1 << 21) == 0 {
            return Err("inconsistent x2APIC mode");
        }
        X2
    } else {
        memory.map_apic(1, base & 0x000f_ffff_ffff_f000)?
    };
    ACCESS.store(access, Ordering::Release);
    Ok(())
}

/// This CPU's local APIC ID, once the local APICs are reachable.
pub fn id() -> Option<u32> {
    let local = Local::access()?;
    Some(if local.0 == X2 {
        local.read(ID)
    } else {
        local.read(ID) >> 24
    })
}

/// Whether the local APICs run in x2APIC mode.
pub fn x2() -> bool {
    ACCESS.load(Ordering::Acquire) == X2
}

// ICR delivery modes and flags, SDM "Interrupt Command Register".
const FIXED: u32 = 0;
const NMI: u32 = 0b100 << 8;
const PENDING: u32 = 1 << 12;
const ASSERT: u32 = 1 << 14;

/// Send `low` to the CPU whose local APIC ID is `apic`, physical
/// destination and no shorthand. Never broadcast: a CPU still parked by
/// Limine has no RealOS IDT, and an interrupt there would reset it.
///
/// Check availability *before* publishing work. Once the receiver sees a
/// ticket it may start the job, so a failed send cannot retract it safely.
/// The callback uses only atomics and returns whether a wakeup is needed.
fn send<T>(
    apic: u32,
    low: u32,
    publish: impl FnOnce() -> Result<(T, bool), &'static str>,
) -> Result<T, &'static str> {
    use realos::lock::Cpu;
    let local = Local::access().ok_or("no local APIC")?;
    if local.0 == X2 {
        if apic == u32::MAX {
            return Err("broadcast x2APIC ID");
        }
        let (result, ring) = publish()?;
        if ring {
            // SDM vol. 3, x2APIC register access ordering: make the job
            // or stop request visible before the non-serializing WRMSR.
            // SAFETY: the ICR MSR exists in x2APIC mode.
            unsafe {
                asm!("mfence", "lfence", options(nostack, preserves_flags));
                wrmsr(0x830, (u64::from(apic) << 32) | u64::from(low));
            }
        }
        return Ok(result);
    }
    if apic >= 0xff {
        return Err("invalid xAPIC destination");
    }
    // Keep handlers out of the check and the two writes, high then low.
    // Never replace a command that the APIC still owns.
    let enabled = crate::sync::Local::mask();
    let ready = command_ready(local);
    #[cfg(feature = "fault-tests")]
    let ready = ready && !(apic == 1 && crate::boot::option("cpu-failures"));
    let result = if ready {
        publish().map(|(result, ring)| {
            if ring {
                local.write(ICR_HIGH, apic << 24);
                local.write(ICR_LOW, low);
            }
            result
        })
    } else {
        Err("xAPIC command still pending")
    };
    crate::sync::Local::restore(enabled);
    result
}

fn command_ready(local: Local) -> bool {
    for _ in 0..100_000 {
        if local.read(ICR_LOW) & PENDING == 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

/// Publish work and wake the CPU at WAKE_VECTOR if it may be asleep.
pub fn wake_cpu(
    apic: u32,
    publish: impl FnOnce() -> Result<(u64, bool), &'static str>,
) -> Result<u64, &'static str> {
    send(apic, FIXED | ASSERT | u32::from(WAKE_VECTOR), publish)
}

/// A software-disabled local APIC can still send IPIs on the PIC path.
/// The reporter counts missing acknowledgments even when a send fails.
pub fn nmi(apic: u32) {
    let _ = send(apic, NMI | ASSERT, || Ok(((), true)));
}

pub fn acknowledge() -> bool {
    let Some(local) = Local::current() else {
        return false;
    };
    local.write(EOI, 0);
    true
}

struct Io(usize);
impl Io {
    // SAFETY: the selector and 32-bit window are in our first UC page.
    // Only used with interrupts disabled during single-CPU setup.
    fn select(&self, index: u32) -> *mut u32 {
        let selector = ptr::with_exposed_provenance_mut::<u32>(self.0);
        unsafe {
            selector.write_volatile(index);
            selector.add(4)
        }
    }
    fn read(&self, index: u32) -> u32 {
        unsafe { self.select(index).read_volatile() }
    }
    fn write(&self, index: u32, value: u32) {
        unsafe {
            self.select(index).write_volatile(value);
        }
    }
}

/// How the local timer wakes the boot CPU.
#[derive(Clone, Copy)]
pub enum Wake {
    /// IA32_TSC_DEADLINE holds a TSC reading. Exact against the clock.
    Deadline,
    /// A one-shot countdown divided by 16, at a rate measured at boot.
    OneShot(Countdown),
}

impl Wake {
    pub fn mode(self) -> &'static str {
        match self {
            Wake::Deadline => "TSC deadline",
            Wake::OneShot(_) => "one-shot",
        }
    }
}

impl fmt::Display for Wake {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Wake::Deadline => f.write_str("Local APIC TSC deadline"),
            Wake::OneShot(c) => write!(
                f,
                "Local APIC one-shot, {} Hz +/- {} ppm",
                c.rate().midpoint(),
                c.rate().uncertainty_ppm()
            ),
        }
    }
}

// Published by Routing::enable before the first wait, then only read.
// The foreground alone arms the timer. The handler only acknowledges.
const NONE: u8 = 0;
const DEADLINE: u8 = 1;
const ONE_SHOT: u8 = 2;
static MODE: AtomicU8 = AtomicU8::new(NONE);
static RATE: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

/// The local timer in use, or None on the PIC path.
pub fn wake() -> Option<Wake> {
    match MODE.load(Ordering::Acquire) {
        DEADLINE => Some(Wake::Deadline),
        ONE_SHOT => {
            let [low, high] = RATE.each_ref().map(|r| r.load(Ordering::Relaxed));
            Interval::new(low, high).map(|i| Wake::OneShot(Countdown::new(i)))
        }
        _ => None,
    }
}

/// Request a local timer interrupt at `deadline` or later, given `now`
/// read just before. Does nothing on the PIC path, where the PIT ticks.
pub fn arm(deadline: Instant, now: Instant) {
    arm_after(deadline.saturating_since(now), || {
        clock::reading_at(deadline)
    });
}

/// Arm from a relative interval and its corresponding absolute TSC
/// reading. During CPU startup, both are relative to that CPU's own TSC.
pub fn arm_after(wait: Duration, reading: impl FnOnce() -> u64) {
    let Some(local) = Local::current() else {
        return;
    };
    match wake() {
        // Zero would disarm. A reading of 1 is in the past and fires at
        // once. Linux fences this write because it computes the deadline
        // from a fresh RDTSC. This one depends only on its inputs.
        // SAFETY: TSC-deadline support was checked before publishing.
        Some(Wake::Deadline) => unsafe { wrmsr(IA32_TSC_DEADLINE, reading().max(1)) },
        // Loading the initial count starts the countdown.
        Some(Wake::OneShot(c)) => local.write(INITIAL_COUNT, c.counts(wait)),
        None => {}
    }
}

/// Withdraw any request. An interrupt raised before this still arrives.
pub fn disarm() {
    let Some(local) = Local::current() else {
        return;
    };
    match MODE.load(Ordering::Acquire) {
        // SAFETY: as in arm.
        DEADLINE => unsafe { wrmsr(IA32_TSC_DEADLINE, 0) },
        // A zero initial count stops the timer.
        ONE_SHOT => local.write(INITIAL_COUNT, 0),
        _ => {}
    }
}

/// Mask the timer so its interrupt never arrives, for a crash test.
#[cfg(feature = "fault-tests")]
pub fn silence() {
    if let Some(local) = Local::current() {
        local.write(LVT_TIMER, local.read(LVT_TIMER) | MASK);
    }
}

pub struct Routing {
    io: Io,
    keyboard: (u32, u32),
    local: Local,
    pub wake: Wake,
}
impl Routing {
    /// Commit: start the local timer in its mode, then the keyboard pin.
    pub fn enable(self) {
        match self.wake {
            Wake::Deadline => {
                self.local
                    .write(LVT_TIMER, u32::from(TIMER_VECTOR) | TSC_DEADLINE_MODE);
                // SDM, TSC-Deadline Mode: order the xAPIC write before any
                // later WRMSR to IA32_TSC_DEADLINE. Harmless in x2APIC mode.
                // SAFETY: a fence has no other effect.
                unsafe { asm!("mfence", options(nostack, preserves_flags)) };
            }
            Wake::OneShot(c) => {
                RATE[0].store(c.rate().low(), Ordering::Relaxed);
                RATE[1].store(c.rate().high(), Ordering::Relaxed);
                self.local.write(LVT_TIMER, u32::from(TIMER_VECTOR));
            }
        }
        let mode = match self.wake {
            Wake::Deadline => DEADLINE,
            Wake::OneShot(_) => ONE_SHOT,
        };
        MODE.store(mode, Ordering::Release);
        let (reg, entry) = self.keyboard;
        self.io.write(reg, entry);
    }
}

/// Enable this CPU's local APIC so that other CPUs' IPIs reach it, with
/// its timer masked. Call on each other CPU with interrupts masked, once
/// the boot CPU made the local APICs reachable.
pub fn enable_cpu() -> Result<(), &'static str> {
    let local = Local::access().ok_or("local APIC unreachable")?;
    let base = rdmsr(0x1b);
    if base & (1 << 11) == 0 {
        return Err("local APIC disabled");
    }
    if (base & (1 << 10) != 0) != (local.0 == X2) {
        return Err("local APIC mode differs from the boot CPU");
    }
    // Software enable with spurious vector 255, accept every priority,
    // and keep the local interrupt pins masked as INIT left them.
    local.write(SVR, 0x1ff);
    local.write(TPR, 0);
    local.write(LINT0, local.read(LINT0) | MASK);
    local.write(LINT1, local.read(LINT1) | MASK);
    local.write(LVT_TIMER, MASK | u32::from(TIMER_VECTOR));
    local.write(INITIAL_COUNT, 0);
    Ok(())
}

/// Start this CPU's timer in the mode the boot CPU chose, idle until
/// armed. Call on each other CPU after the boot CPU enabled routing.
pub fn start_timer() -> Result<(), &'static str> {
    let local = Local::current().ok_or("no local timer chosen")?;
    match MODE.load(Ordering::Acquire) {
        DEADLINE => {
            if __cpuid(1).ecx & (1 << 24) == 0 {
                return Err("no TSC deadline on this CPU");
            }
            local.write(LVT_TIMER, u32::from(TIMER_VECTOR) | TSC_DEADLINE_MODE);
            // SAFETY: as in Routing::enable, with the feature checked on
            // this CPU.
            unsafe {
                asm!("mfence", options(nostack, preserves_flags));
                wrmsr(IA32_TSC_DEADLINE, 0);
            }
        }
        ONE_SHOT => {
            local.write(DIVIDE, DIVIDE_BY_16);
            local.write(LVT_TIMER, u32::from(TIMER_VECTOR));
        }
        _ => return Err("no local timer chosen"),
    }
    Ok(())
}

/// Prepare the keyboard pin, still masked, and choose the local timer.
/// Failures before the commit leave the previous routing intact, so a
/// PC-compatible guest can use the PIC.
pub fn prepare(p: &Platform, memory: &mut Memory) -> Result<Routing, &'static str> {
    let features = __cpuid(1);
    map_local(memory)?;
    let local = Local::access().ok_or("local APIC unreachable")?;
    let x2 = local.0 == X2;
    if !x2 && rdmsr(0x1b) & 0x000f_ffff_ffff_f000 != p.lapic {
        return Err("local APIC address mismatch");
    }
    if __cpuid(0x80000000).eax < 0x80000001
        || __cpuid(0x80000001).edx & (1 << 20) == 0
        || rdmsr(0xc0000080) & (1 << 11) == 0
    {
        return Err("NX not enabled");
    }
    let owner = |r: Route| {
        p.controllers()
            .iter()
            .filter(|io| io.first <= r.gsi)
            .max_by_key(|io| io.first)
            .ok_or("missing I/O APIC")
    };
    let chip = owner(p.keyboard)?;
    let address = memory.map_apic(0, chip.address.into())?;
    let id = if x2 {
        local.read(ID)
    } else {
        local.read(ID) >> 24
    };
    if id >= 255 {
        return Err("destination needs interrupt remapping");
    }
    let io = Io(address);
    let version = io.read(1);
    let max_pin = (version >> 16) & 255;
    if max_pin > 119 || version & 255 == 0 || version & 255 == 255 {
        return Err("invalid I/O APIC version");
    }
    let register = |r: Route| {
        let n = r.gsi - chip.first;
        (n <= max_pin).then_some(0x10 + 2 * n)
    };
    let reg = register(p.keyboard).ok_or("interrupt outside I/O APIC range")?;
    let keyboard = (reg, p.keyboard.entry(33));
    // The timer counts only while the local APIC is software enabled.
    // If it proves unusable, restore the register so that the PIC still
    // reaches LINT0 through the legacy virtual wire.
    let spurious = local.read(SVR);
    local.write(SVR, 0x1ff); // software enable, vector 255
    let wake = choose_timer(local, features.ecx & (1 << 24) != 0).inspect_err(|_| {
        local.write(SVR, spurious);
    })?;
    // Nothing below can fail. Disable interrupt delivery from the legacy
    // virtual wire before routing the keyboard directly to the BSP. The
    // local timer replaces the PIT, so keep the PIT's pin masked if it
    // shares this chip. Leave other pins alone.
    io.write(reg, MASK);
    io.write(reg + 1, id << 24);
    io.write(reg, keyboard.1 | MASK);
    if let Some(pit) = owner(p.timer)
        .ok()
        .filter(|io| io.address == chip.address)
        .and_then(|_| register(p.timer))
    {
        io.write(pit, io.read(pit) | MASK);
    }
    local.write(LINT0, local.read(LINT0) | MASK);
    local.write(TPR, 0); // accept all priorities
    LOCAL.store(local.0, Ordering::Release);
    Ok(Routing {
        io,
        keyboard,
        local,
        wake,
    })
}

/// Prefer the TSC deadline, which needs no calibration. Otherwise
/// measure the one-shot countdown against the calibrated TSC.
fn choose_timer(local: Local, deadline: bool) -> Result<Wake, &'static str> {
    // Stop anything firmware left running. Like Linux, mask the timer
    // and also clear its count, which some processors need.
    local.write(LVT_TIMER, MASK | u32::from(TIMER_VECTOR));
    local.write(INITIAL_COUNT, 0);
    if deadline {
        // SAFETY: CPUID.01H:ECX[24] reports IA32_TSC_DEADLINE.
        unsafe { wrmsr(IA32_TSC_DEADLINE, 0) };
        return Ok(Wake::Deadline);
    }
    local.write(DIVIDE, DIVIDE_BY_16);
    let rate = clock::rate().ok_or("clock unavailable")?;
    // The largest count lasts at least 0.4 s at any plausible rate, so it
    // never runs out during calibration.
    local.write(INITIAL_COUNT, u32::MAX);
    let count = || u64::from(local.read(CURRENT_COUNT));
    let mut latest = timer::Latest::default();
    let mut outcome = Err("local APIC timer not measured");
    // The first, short pass warms caches and, in QEMU, translated code.
    // Its readings were 15-30 us wide there. Then 10 ms trials, like the
    // TSC's, until the latest three agree, at most six.
    for pass in 0..7 {
        let start = clock::sample(count);
        crate::hardware::wait(
            Duration::from_millis(if pass == 0 { 1 } else { 10 }),
            || false,
        );
        let end = clock::sample(count);
        let Some(trial) = timer::trial(start, end, rate) else {
            outcome = Err("local APIC timer not counting");
            break;
        };
        if pass > 0 {
            outcome = latest.push(trial);
            if outcome.is_ok() {
                break;
            }
        }
    }
    local.write(INITIAL_COUNT, 0);
    outcome.map(Wake::OneShot)
}
