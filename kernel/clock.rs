//! The kernel clock: the TSC in nanoseconds since the processor check.
//! Calibration runs once on the boot CPU, before interrupts start. It
//! times the TSC against the HPET, or else PIT channel 2, and compares the
//! result with the rate CPUID reports. See docs/DESIGN.md#clock.
use crate::{
    hardware::{self, Serial},
    memory::Memory,
    platform::Discovery,
};
use core::{
    arch::asm,
    fmt::{self, Write},
    ptr,
    sync::atomic::{
        AtomicU64,
        Ordering::{Acquire, Relaxed, Release},
    },
    time::Duration,
};
use realos::{
    clock::{
        self, Choice, Counter, Instant, Interval, Monotonic, Period, Rate, Sample, Source, Trial,
    },
    cpu::{Feature, Nominal, Processor},
};

// Written once on the boot CPU before interrupts start, then only read.
static BASE: AtomicU64 = AtomicU64::new(0);
static HZ: AtomicU64 = AtomicU64::new(0);
// Updated by readers to clamp stale readings.
static LATEST: Monotonic = Monotonic::new();

/// Bracket calibration I/O with serializing instructions. CPUID works
/// without assuming firmware made LFENCE dispatch serializing on AMD.
/// Only calibration and processor checks pay for them.
pub fn tsc() -> u64 {
    let cycles: u64;
    // SAFETY: TSC checked at entry. Preserve LLVM's reserved RBX and
    // declare all other CPUID clobbers. Both the stack and flags may be
    // used. The compiler cannot move memory accesses across this block.
    unsafe {
        asm!(
            "push rbx", "xor eax, eax", "cpuid",
            "rdtsc", "shl rdx, 32", "or rax, rdx", "mov r8, rax",
            "xor eax, eax", "cpuid", "pop rbx",
            out("r8") cycles,
            out("rax") _, out("rcx") _, out("rdx") _,
        );
    }
    #[cfg(feature = "fault-tests")]
    let cycles = skew(cycles);
    cycles
}

// In a disposable one-shot timer guest, put one CPU far ahead without
// writing any CPU register. Apply the same offset to both read paths.
#[cfg(feature = "fault-tests")]
fn skew(raw: u64) -> u64 {
    if crate::cpus::number() == 2 && crate::boot::option("clock-skew") {
        raw.wrapping_add(1 << 36)
    } else {
        raw
    }
}

/// Capture the epoch once on the boot CPU after the TSC check. No time
/// is published until calibration succeeds.
pub fn start() {
    BASE.store(tsc(), Relaxed);
}

/// The calibrated TSC rate, once published.
pub fn rate() -> Option<Rate> {
    Rate::new(HZ.load(Acquire))
}

fn counter() -> Option<Counter> {
    Some(Counter {
        rate: rate()?,
        base: BASE.load(Relaxed),
    })
}

fn read() -> Option<Instant> {
    let counter = counter()?;
    // SAFETY: a rate is only published after the TSC check. The atomic
    // maximum rejects stale observations. No device I/O is timed here.
    let raw = unsafe { core::arch::x86_64::_rdtsc() };
    #[cfg(feature = "fault-tests")]
    let raw = skew(raw);
    Some(LATEST.observe(counter.instant(raw)))
}

/// Safe to call from a crash report at any stage.
pub fn uptime() -> Option<Duration> {
    read().map(Instant::elapsed)
}

/// Only the interactive path requires deadlines and checks calibration.
pub fn now() -> Instant {
    read().expect("clock unavailable")
}

/// The instant `d` from now.
pub fn after(d: Duration) -> Instant {
    now() + d
}

/// The first TSC reading at or after `deadline`, for the TSC deadline.
pub fn reading_at(deadline: Instant) -> u64 {
    counter().expect("clock unavailable").reading_at(deadline)
}

/// How the clock's rate was chosen, for the reports.
#[derive(Clone, Copy, Debug)]
pub struct Calibration {
    pub choice: Option<Choice>,
    pub firmware: Result<Nominal, &'static str>,
    /// The reference that measured the TSC, and the rates it allows.
    pub measured: Option<(&'static str, Interval)>,
    /// References that could not measure it, and why.
    pub skipped: [Option<(&'static str, &'static str)>; 2],
    pub invariant: bool,
}

// Each trial times about 10 ms, as Linux's PIT calibration does. Three
// trials must agree. Limit each probe by reads even if both clocks stop.
const TRIALS: usize = 3;
const WINDOW_FEMTOS: u64 = 10_000_000_000_000;
const PIT_COUNT: u16 = 11_932;
const POLLS: u32 = 2_000_000;

pub fn calibrate(cpu: &Processor, machine: &Discovery, memory: &mut Memory) -> Calibration {
    let firmware = cpu.nominal_tsc().and_then(|n| {
        Rate::new(n.hz)
            .map(|_| n)
            .ok_or("CPUID rate outside 0.1-10 GHz")
    });
    let mut skipped = [None; 2];
    let address = machine
        .as_ref()
        .map_err(|_| "no ACPI tables")
        .and_then(|p| p.hpet);
    let hpet = address.and_then(|a| measure_hpet(a, memory));
    let measured = match hpet {
        Ok(i) => Some(("HPET", i)),
        Err(e) => {
            skipped[0] = Some(("HPET", e));
            match measure_pit() {
                Ok(i) => Some(("PIT", i)),
                Err(e) => {
                    skipped[1] = Some(("PIT", e));
                    None
                }
            }
        }
    };
    let choice = clock::choose(
        firmware.ok().and_then(|n| Rate::new(n.hz)),
        measured.map(|m| m.1),
    );
    // Even a valid nominal rate cannot make a frozen counter useful.
    let choice = choice.filter(|_| tsc() > BASE.load(Relaxed));
    if let Some(selected) = choice {
        HZ.store(selected.rate.hz(), Release);
    }
    let calibration = Calibration {
        choice,
        firmware,
        measured,
        skipped,
        invariant: cpu.has(Feature::InvariantTsc),
    };
    let _ = writeln!(Serial, "[clock] {}", calibration.summary());
    for note in calibration.notes() {
        let _ = writeln!(Serial, "[clock] {note}");
    }
    calibration
}

/// The narrowest of three bracketed readings. An SMI or a slow bus
/// widens a bracket and the interval derived from it, never the result.
pub fn sample(read: impl Fn() -> u64) -> Sample {
    let take = || {
        let before = tsc();
        let value = read();
        Sample {
            before,
            value,
            after: tsc(),
        }
    };
    let width = |s: &Sample| s.after.wrapping_sub(s.before);
    let (a, b, c) = (take(), take(), take());
    [b, c]
        .into_iter()
        .fold(a, |best, s| if width(&s) < width(&best) { s } else { best })
}

/// IA-PC HPET specification 1.0a, section 2.3: capabilities at 0x000 with
/// COUNTER_CLK_PERIOD in femtoseconds in bits 63:32, configuration at
/// 0x010 with ENABLE_CNF in bit 0 and LEG_RT_CNF in bit 1, and the main
/// counter at 0x0F0. The low 32 bits suffice for a 10 ms window.
fn measure_hpet(address: u64, memory: &mut Memory) -> Result<Interval, &'static str> {
    let page = address & !0xfff;
    let offset = address - page;
    let base = memory.map_registers(page, offset + 1024)? + offset as usize;
    // SAFETY: map_registers mapped the 1 KiB block uncached for the rest
    // of the boot, and nothing else uses the HPET. Every register is read
    // and written with aligned 32-bit accesses, which the HPET supports.
    let register = |at: usize| ptr::with_exposed_provenance_mut::<u32>(base + at);
    let read = |at: usize| unsafe { register(at).read_volatile() };
    let period = u64::from(read(0x04));
    // Section 2.3.4: the period is nonzero and at most 100 ns.
    if period == 0 || period > 100_000_000 {
        return Err("invalid HPET period");
    }
    let ticks = WINDOW_FEMTOS / period;
    if ticks > u64::from(u32::MAX) {
        return Err("HPET wraps inside calibration window");
    }
    let config = read(0x10);
    if config & 1 == 0 {
        // Never start a stopped block if doing so could deliver a
        // comparator interrupt or take over the PIT and RTC routes.
        let last = (read(0) >> 8) & 31;
        if last >= 24 {
            return Err("HPET comparators outside register block");
        }
        if config & 2 != 0 || (0..=last).any(|n| read(0x100 + 0x20 * n as usize) & 4 != 0) {
            return Err("HPET interrupt routes in use");
        }
        // SAFETY: configuration is an aligned, exclusively owned register.
        unsafe { register(0x10).write_volatile(config | 1) };
    }
    let result = hpet_trials(
        || u64::from(read(0xf0)),
        ticks,
        Period::femtoseconds(period),
    );
    if config & 1 == 0 {
        // SAFETY: restore the previous enable state even on a failed probe.
        unsafe { register(0x10).write_volatile(config) };
    }
    result
}

fn hpet_trials(
    counter: impl Fn() -> u64,
    ticks: u64,
    period: Period,
) -> Result<Interval, &'static str> {
    let mut trials = [Trial::default(); TRIALS];
    for trial in &mut trials {
        let start = sample(&counter);
        let advanced = || counter().wrapping_sub(start.value) & u64::from(u32::MAX) >= ticks;
        if !(0..POLLS).any(|_| advanced()) {
            return Err("HPET counter not advancing");
        }
        let end = sample(&counter);
        *trial = clock::between(start, end, period, u64::from(u32::MAX))
            .ok_or("HPET readings out of order")?;
    }
    clock::measure(trials)
}

fn measure_pit() -> Result<Interval, &'static str> {
    let mut trials = [Trial::default(); TRIALS];
    for trial in &mut trials {
        let (written, risen) = hardware::pit_countdown(PIT_COUNT, tsc, POLLS)?;
        *trial = clock::countdown(written, risen, PIT_COUNT.into(), Period::PIT)
            .ok_or("PIT readings out of order")?;
    }
    clock::measure(trials)
}

struct Firmware(Nominal);
impl fmt::Display for Firmware {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(if self.0.estimate {
            "CPUID 16h estimate"
        } else {
            "CPUID 15h"
        })
    }
}

impl Calibration {
    /// One line: the rate and where it came from.
    pub fn summary(&self) -> impl fmt::Display + '_ {
        Summary(self)
    }

    /// Why firmware data or a reference went unused, one line each.
    pub fn notes(&self) -> impl Iterator<Item = Note> + '_ {
        let firmware = self.firmware.err().map(|e| Note("CPUID", e));
        let skipped = self
            .skipped
            .iter()
            .flatten()
            .map(|&(name, e)| Note(name, e));
        let invariant = (!self.invariant).then_some(Note("TSC", "not marked invariant"));
        firmware.into_iter().chain(skipped).chain(invariant)
    }
}

pub struct Note(&'static str, &'static str);
impl fmt::Display for Note {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{:<12} {}", self.0, self.1)
    }
}

struct Summary<'a>(&'a Calibration);
impl fmt::Display for Summary<'_> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let c = self.0;
        let Some(Choice { rate, source }) = c.choice else {
            return f.write_str("Unavailable. No usable TSC calibration.");
        };
        let by = |f: &mut fmt::Formatter| match c.measured {
            Some((name, _)) => f.write_str(name),
            None => Ok(()),
        };
        match (source, c.firmware) {
            (Source::Confirmed, Ok(n)) => {
                write!(f, "TSC {rate} from {}, confirmed by ", Firmware(n))?;
                by(f)
            }
            (Source::Unconfirmed, Ok(n)) => {
                write!(f, "TSC {rate} from {}, not confirmed", Firmware(n))
            }
            (Source::Contradicted(hz), Ok(n)) => {
                write!(f, "TSC {rate} measured by ")?;
                by(f)?;
                match Rate::new(hz) {
                    Some(r) => write!(f, ". {} gave {r}", Firmware(n)),
                    None => Ok(()),
                }
            }
            (Source::Measured, _) => {
                write!(f, "TSC {rate} measured by ")?;
                by(f)
            }
            _ => f.write_str("Inconsistent calibration data"),
        }
    }
}
