//! Boot processor on a PC platform. Only one processor is active. The foreground is the
//! only consumer of the keyboard queue and IRQ1 is its only producer.
use core::{
    arch::{asm, global_asm},
    fmt,
    sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::*},
    time::Duration,
};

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

pub struct Serial;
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

impl fmt::Write for Serial {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            for _ in 0..4096 {
                let state = input(0x3fd);
                if state == 0xff {
                    return Ok(());
                }
                if state & 0x20 != 0 {
                    out(0x3f8, byte);
                    break;
                }
            }
        }
        Ok(())
    }
}

pub fn halt() -> ! {
    loop {
        // A final report must stay visible until power-off or reset.
        unsafe { asm!("cli", "hlt", options(nomem, nostack)) }
    }
}

// The PIT's periodic interrupt wakes the idle CPU until deadline timers
// replace it (roadmap v0.3, step 2). Time comes from crate::clock.
static TICKS: AtomicU64 = AtomicU64::new(0);
const TICK_HZ: u64 = 100;

#[unsafe(no_mangle)]
extern "C" fn timer_interrupt() {
    TICKS.fetch_add(1, Relaxed);
    if !crate::apic::acknowledge() {
        out(0x20, 0x20);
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

pub fn next() -> Option<u8> {
    // On one CPU, disabling interrupts covers the empty check. STI delays
    // interrupt delivery until after HLT, closing the lost-wakeup window.
    unsafe { asm!("cli", options(nostack)) }
    let tail = TAIL.load(Relaxed);
    if tail == HEAD.load(Acquire) {
        unsafe { asm!("sti", "hlt", options(nostack)) }
        None
    } else {
        let value = QUEUE[tail as usize].load(Relaxed);
        TAIL.store(tail.wrapping_add(1), Release);
        unsafe { asm!("sti", options(nostack)) }
        Some(value)
    }
}

// CMOS RAM index and data ports. Index bit 7 masks NMI on PCs and the
// index port is often write-only, so keep NMIs enabled, as Linux does.
// Only the foreground reads the clock, so index and data cannot interleave.
fn cmos(index: u8) -> u8 {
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
    loop {
        if let Some(key) = next().and_then(|b| kb.decode(b)) {
            return key;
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
    let reload = (1_193_182 / TICK_HZ) as u16;
    out(0x43, 0x34);
    out(0x40, reload as u8);
    out(0x40, (reload >> 8) as u8);
    match route {
        Ok(pins) => pins.enable(),
        Err(_) => out(0x21, 0xfc),
    }
    // IDT is installed and only the timer and keyboard are unmasked.
    unsafe { asm!("sti", options(nostack)) }
    // Avoid entering a permanent HLT wait with a dead timer route. The
    // TSC clock is independent of the interrupt being tested.
    assert!(
        wait(Duration::from_secs(2), || TICKS.load(Relaxed) >= 2),
        "No timer ticks via {}",
        crate::apic::name()
    );
    let _ = writeln!(Serial, "[irq] timer verified");
}
