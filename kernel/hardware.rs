//! Boot processor on a PC platform. The shell runs on the boot CPU, which
//! IRQ1 targets. The foreground is the only consumer of the keyboard queue
//! and IRQ1 is its only producer. Other CPUs only run jobs.
use crate::sync::{Local, Lock};
use core::{
    arch::{asm, global_asm},
    fmt,
    sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::*},
    time::Duration,
};
use realos::{clock::Instant, lock::Cpu};

global_asm!(include_str!("irq.S"));

// Private to this module. Ring 0 on the PC target, with exclusive ownership
// of the legacy PIC, PIT, keyboard controller and serial ports used below.
fn out(port: u16, byte: u8) {
    unsafe { asm!("out dx, al", in("dx") port, in("al") byte, options(nostack, preserves_flags)) }
}
fn input(port: u16) -> u8 {
    let result: u8;
    unsafe { asm!("in al, dx", in("dx") port, out("al") result, options(nostack, preserves_flags)) }
    result
}

pub fn init_serial() {
    for (r, v) in [
        (1, 0),
        (3, 0x80),
        (0, 1),
        (1, 0),
        (3, 3),
        (2, 0xc7),
        (4, 0xb),
    ] {
        out(0x3f8 + r, v);
    }
}

// COM1. Wait for the transmitter before each byte. Absent ports read 0xff.
fn transmit(s: &str) {
    for byte in s.bytes() {
        for _ in 0..4096 {
            let state = input(0x3fd);
            if state == 0xff {
                return;
            }
            if state & 0x20 != 0 {
                out(0x3f8, byte);
                break;
            }
        }
    }
}

// Keeps each record whole when several CPUs log. Held while a slow UART
// drains, so it leaves interrupts enabled. No handler logs.
static SERIAL: Lock<()> = Lock::new("Serial", ());

/// Serial output. A formatted record, such as one `writeln!`, is written
/// under one lock.
pub struct Serial;
impl fmt::Write for Serial {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let _record = SERIAL.lock();
        transmit(s);
        Ok(())
    }
    fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> fmt::Result {
        let _record = SERIAL.lock();
        fmt::write(&mut RawSerial, args)
    }
}

/// Serial output without the lock, for the crash reporter alone. Another
/// CPU may have stopped while holding it.
pub struct RawSerial;
impl fmt::Write for RawSerial {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        transmit(s);
        Ok(())
    }
}

pub fn halt() -> ! {
    loop {
        // A final report must stay visible until power-off or reset.
        unsafe { asm!("cli", "hlt", options(nomem, nostack)) }
    }
}

// On the APIC path the local timer wakes the CPU at each deadline and
// the PIT stays stopped. The PIC diagnostic path keeps the PIT's periodic
// interrupt. Either interrupt only wakes the CPU. Time comes from
// crate::clock and the wait decides what a wakeup means.
static TICKS: AtomicU64 = AtomicU64::new(0);
static LOCAL_TICKS: AtomicU64 = AtomicU64::new(0);
const TICK_HZ: u64 = 100;

#[unsafe(no_mangle)]
extern "C" fn timer_interrupt() {
    TICKS.fetch_add(1, Relaxed);
    if !crate::apic::acknowledge() {
        out(0x20, 0x20);
    }
}

#[unsafe(no_mangle)]
extern "C" fn local_timer_interrupt() {
    LOCAL_TICKS.fetch_add(1, Relaxed);
    crate::cpus::this().timer.fetch_add(1, Relaxed);
    crate::apic::acknowledge();
}

/// Another CPU posted work. The interrupt only ends a halt, and the woken
/// CPU's wait loop finds the work.
#[unsafe(no_mangle)]
extern "C" fn wake_interrupt() {
    crate::cpus::this().wakes.fetch_add(1, Relaxed);
    crate::apic::acknowledge();
}

/// Timer interrupts handled since boot, on every CPU: local APIC, then PIT.
pub fn timer_interrupts() -> (u64, u64) {
    (LOCAL_TICKS.load(Relaxed), TICKS.load(Relaxed))
}

/// What wakes the CPU, for the reports.
pub struct WakeSource;
impl fmt::Display for WakeSource {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match crate::apic::wake() {
            Some(wake) => write!(f, "{wake}"),
            None => write!(f, "PIT every {} ms", 1000 / TICK_HZ),
        }
    }
}

static QUEUE: [AtomicU8; 256] = [const { AtomicU8::new(0) }; 256];
static HEAD: AtomicU8 = AtomicU8::new(0);
static TAIL: AtomicU8 = AtomicU8::new(0);
pub static DROPPED: AtomicU64 = AtomicU64::new(0);

// The standalone check polls with IF clear. The shell reads only in IRQ1.
pub fn read_keyboard() -> Option<u8> {
    let state = input(0x64);
    if state & 1 == 0 {
        return None;
    }
    let byte = input(0x60);
    (state & 0xe0 == 0).then_some(byte)
}

#[unsafe(no_mangle)]
extern "C" fn keyboard_interrupt() {
    if let Some(byte) = read_keyboard() {
        let head = HEAD.load(Relaxed);
        if head.wrapping_add(1) == TAIL.load(Acquire) {
            DROPPED.fetch_add(1, Relaxed);
        } else {
            QUEUE[head as usize].store(byte, Relaxed);
            HEAD.store(head.wrapping_add(1), Release);
        }
    }
    if !crate::apic::acknowledge() {
        out(0x20, 0x20);
    }
}

/// The primitives of realos::wait on the boot CPU. IRQ1 is routed to the
/// boot CPU, where the shell also runs, so masking interrupts covers the
/// queue check and the decision to halt. Other CPUs' jobs use a
/// realos::wait::Doorbell instead, in crate::cpus.
#[derive(Default)]
struct BootCpu {
    halted: bool,
}
impl realos::wait::Idle for BootCpu {
    type Event = u8;
    fn take(&mut self) -> Option<u8> {
        let tail = TAIL.load(Relaxed);
        if tail == HEAD.load(Acquire) {
            return None;
        }
        let value = QUEUE[tail as usize].load(Relaxed);
        TAIL.store(tail.wrapping_add(1), Release);
        Some(value)
    }
    fn now(&mut self) -> Instant {
        crate::clock::now()
    }
    fn arm(&mut self, deadline: Instant, now: Instant) {
        crate::apic::arm(deadline, now);
    }
    fn disarm(&mut self) {
        crate::apic::disarm();
    }
    fn halt(&mut self) {
        self.halted = true;
        // STI delays interrupt delivery until after HLT, closing the
        // lost-wakeup window. The handler runs, then CLI masks again.
        // SAFETY: ring 0. Only the timer and keyboard are unmasked.
        unsafe { asm!("sti", "hlt", "cli", options(nostack)) }
    }
}

/// The next scan code, or None once the clock reaches `until`. Sleeps
/// between interrupts. Without a deadline no timer is armed. Call with
/// interrupts enabled, which is how the shell always runs.
pub fn byte(until: Option<Instant>) -> Option<u8> {
    wait_byte(&mut BootCpu::default(), until)
}

fn wait_byte(cpu: &mut BootCpu, until: Option<Instant>) -> Option<u8> {
    // Masking and unmasking are compiler barriers for the queue accesses.
    assert!(Local::mask(), "wait with interrupts masked");
    let result = realos::wait::next(cpu, until);
    // A timer interrupt raised before disarm arrives here and only wakes
    // the CPU.
    Local::restore(true);
    result
}

// CMOS RAM index and data ports. Index bit 7 masks NMI on PCs and the
// index port is often write-only, so keep NMIs enabled, as Linux does.
// The lock keeps each index write with its data read. Only the shell reads
// the clock today. No handler does.
static CMOS: Lock<()> = Lock::new("CMOS", ());
fn cmos(index: u8) -> u8 {
    let _pair = CMOS.lock();
    out(0x70, index & 0x7f);
    input(0x71)
}

/// Read a consistent snapshot of the clock registers. Wait while status
/// register A reports an update in progress, then require two reads to
/// agree. An absent chip reads 0xff and never finishes an update.
pub fn read_clock(century: Option<u8>) -> Result<realos::rtc::Registers, &'static str> {
    // MC146818A register D, VRT. Reading D can itself set the valid bit.
    // We never set the clock, so remember a loss of validity for this boot.
    static TIME_INVALID: AtomicBool = AtomicBool::new(false);
    let snapshot = || {
        // An update lasts under 2 ms. Each poll makes two bus accesses.
        (0..100_000).find(|_| cmos(0x0a) & 0x80 == 0)?;
        Some(realos::rtc::Registers {
            second: cmos(0),
            minute: cmos(2),
            hour: cmos(4),
            day: cmos(7),
            month: cmos(8),
            year: cmos(9),
            century: century.map(cmos),
            status_b: cmos(0x0b),
        })
    };
    for _ in 0..5 {
        let first = snapshot().ok_or("clock not responding")?;
        if snapshot() == Some(first) {
            if TIME_INVALID.load(Relaxed) || cmos(0x0d) & 0x80 == 0 {
                TIME_INVALID.store(true, Relaxed);
                return Err("RTC reports invalid time");
            }
            return Ok(first);
        }
    }
    Err("clock kept changing")
}

/// Poll until `done` holds or `limit` passes. The clock runs from the TSC,
/// so a wait ends even without interrupts. Called after calibration.
pub fn wait(limit: Duration, done: impl FnMut() -> bool) -> bool {
    realos::clock::wait_until(crate::clock::now, crate::clock::after(limit), done)
        .expect("cannot time device wait")
}

/// TSC readings taken just before and just after an event.
pub type Bracket = (u64, u64);

/// Count PIT channel 2 down from `count` in mode 0 and time it with `tsc`.
/// Returns the TSC readings around the count's last write and around the
/// output's rise. Port 0x61 bit 0 gates counter 2, bit 1 drives the
/// speaker, bits 2 and 3 enable NMI sources and bit 5 reads counter 2's
/// output (Intel 8254 datasheet, mode 0; Intel 500 Series chipset
/// datasheet, NMI Status and Control). Bounded even with a stalled TSC.
pub fn pit_countdown(
    count: u16,
    tsc: impl Fn() -> u64,
    polls: u32,
) -> Result<(Bracket, Bracket), &'static str> {
    let saved = input(0x61);
    if saved == 0xff {
        return Err("no PIT status port");
    }
    // Gate on, speaker off, NMI enables unchanged.
    out(0x61, (saved & 0x0c) | 0x01);
    // Channel 2, low then high byte, mode 0, binary. The control word
    // drives the output low until the count runs out.
    out(0x43, 0xb0);
    out(0x42, count as u8);
    let before = tsc();
    out(0x42, (count >> 8) as u8);
    let after = tsc();
    // Only test OUT after both bytes are loaded. QEMU still presents
    // the previous count between writes. Require a low then a high.
    let result = realos::clock::poll_edge(tsc, || input(0x61) & 0x20 != 0, polls)
        .map(|rise| ((before, after), rise))
        .ok_or("no PIT channel 2 transition");
    out(0x61, saved & 0x0f);
    result
}

/// Sleep until the next decoded key press.
pub fn key(kb: &mut realos::Keyboard) -> realos::Key {
    idle_key(kb).0
}

/// Also tell the hardware test whether this wait actually halted.
/// A queued key alone gives no evidence of waking from idle.
pub fn idle_key(kb: &mut realos::Keyboard) -> (realos::Key, bool) {
    let mut cpu = BootCpu::default();
    loop {
        if let Some(key) = wait_byte(&mut cpu, None).and_then(|b| kb.decode(b)) {
            return (key, cpu.halted);
        }
    }
}

struct KeyboardPorts;
impl realos::i8042::Ports for KeyboardPorts {
    fn status(&mut self) -> u8 {
        input(0x64)
    }
    fn read(&mut self) -> u8 {
        input(0x60)
    }
    fn command(&mut self, byte: u8) {
        out(0x64, byte);
    }
    fn write(&mut self, byte: u8) {
        out(0x60, byte);
    }
}

pub fn init_keyboard(machine: &crate::platform::Discovery, irq: bool) {
    use crate::boot::{self, Stage};
    use core::fmt::Write;
    let legacy = machine.as_ref().map(|p| p.legacy_pic).unwrap_or(true);
    boot::enter(Stage::Keyboard);
    let advertised = machine.as_ref().ok().and_then(|p| p.i8042);
    if advertised == Some(false) {
        let _ = writeln!(Serial, "[kbd] FADT flag clear, checking PC controller");
    }
    realos::i8042::start(&mut KeyboardPorts, advertised, legacy, irq)
        .unwrap_or_else(|e| panic!("{e}"));
    let _ = writeln!(Serial, "[kbd] keyboard acknowledged scanning");
}

/// Ask the controller acknowledged by init_keyboard to pulse the reset line.
pub fn pulse_reset() -> Result<(), realos::i8042::Failure> {
    realos::i8042::pulse_reset(&mut KeyboardPorts)
}

pub fn init(machine: &crate::platform::Discovery, memory: &mut crate::memory::Memory) {
    use core::fmt::Write;
    let legacy = machine.as_ref().map(|p| p.legacy_pic).unwrap_or(true);
    use crate::boot::{self, Stage};
    boot::enter(Stage::Interrupts);
    if legacy {
        // 8259A initialization words. Route IRQs to 32..47 and mask both PICs.
        for (port, value) in [
            (0x20, 0x11),
            (0xa0, 0x11),
            (0x21, 32),
            (0xa1, 40),
            (0x21, 4),
            (0xa1, 2),
            (0x21, 1),
            (0xa1, 1),
            (0x21, 0xff),
            (0xa1, 0xff),
        ] {
            out(port, value);
            out(0x80, 0);
        }
    }
    let route = if boot::option("irq=pic") {
        Err("PIC selected at boot")
    } else {
        machine
            .as_ref()
            .map_err(|&e| e)
            .and_then(|p| crate::apic::prepare(p, memory))
    };
    if let Err(e) = &route {
        assert!(
            legacy && !boot::option("irq=apic"),
            "APIC routing unavailable: {e}"
        );
        let _ = writeln!(Serial, "[irq] fallback: {e}");
    }
    let _ = writeln!(Serial, "[irq] {}", crate::apic::name());

    init_keyboard(machine, true);
    boot::enter(Stage::Timer);
    // Avoid entering a permanent HLT wait with a dead timer route. The
    // TSC clock is independent of the interrupt being tested.
    match route {
        Ok(routing) => {
            // Channel 0, mode 0, without a count: no further edges.
            out(0x43, 0x30);
            let wake = routing.wake;
            routing.enable();
            #[cfg(feature = "fault-tests")]
            if boot::option("silent-timer") {
                crate::apic::silence();
            }
            // IDT is installed and only the local timer and keyboard are
            // unmasked. Arm twice to check that the timer rearms.
            unsafe { asm!("sti", options(nostack)) }
            for _ in 0..2 {
                let before = LOCAL_TICKS.load(Relaxed);
                let now = crate::clock::now();
                crate::apic::arm(now + Duration::from_millis(1), now);
                let fired = || LOCAL_TICKS.load(Relaxed) > before;
                assert!(
                    wait(Duration::from_secs(2), fired),
                    "No timer interrupt via {} {}",
                    crate::apic::name(),
                    wake.mode()
                );
            }
            crate::apic::disarm();
            let _ = writeln!(Serial, "[irq] timer verified: {wake}");
        }
        Err(_) => {
            let reload = (1_193_182 / TICK_HZ) as u16;
            out(0x43, 0x34);
            out(0x40, reload as u8);
            out(0x40, (reload >> 8) as u8);
            out(0x21, 0xfc);
            // IDT is installed and only the timer and keyboard are unmasked.
            unsafe { asm!("sti", options(nostack)) }
            assert!(
                wait(Duration::from_secs(2), || TICKS.load(Relaxed) >= 2),
                "No timer ticks via {}",
                crate::apic::name()
            );
            let _ = writeln!(Serial, "[irq] timer verified: {}", WakeSource);
        }
    }
}
