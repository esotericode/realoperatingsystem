//! Terminal error path. No console, heap, locks, input or scheduler required.
//! The first CPU to fail reports. It sends every other CPU running kernel
//! code an NMI and waits a bounded time for each to stop. Any other CPU
//! stops without touching the shared reporter stack, the display or the
//! serial port.
use crate::{
    apic, boot,
    cpus::{self, Cpu},
    descriptors,
    hardware::{self, RawSerial},
    threads,
    video::{BG, GOLD, MUTED, Video, WHITE},
};
use core::{
    arch::asm,
    fmt::{self, Write},
    panic::PanicInfo,
};
use realos::stop::Stop;

const RED: u32 = 0xff897c;
static STOP: Stop = Stop::new();
// Linux waits up to a second for other CPUs to acknowledge its stop
// request (native_stop_other_cpus, arch/x86/kernel/smp.c in v6.18).
// Before calibration, use 2^30 raw counts (about a third of a second
// at 3 GHz). A frozen counter also ends the wait after 65,536 polls.
const EARLY_STOP_COUNTS: u64 = 1 << 30;

/// Called with interrupts masked on the failing CPU's entry stack, before
/// the reporter stack is used. Exactly one CPU gets true.
#[unsafe(no_mangle)]
extern "C" fn elect_reporter() -> bool {
    STOP.elect()
}

/// Join the stop protocol, before running kernel code that a reporter
/// may need to stop. False if a report has begun: then stop at once.
pub fn join(cpu: &Cpu) -> bool {
    cpu.stop.join(&STOP)
}

/// A CPU that lost the election, or received the reporter's NMI, runs
/// nothing more.
pub fn stop_this_cpu() -> ! {
    let cpu = cpus::this();
    // A disposable VM checks that the reporter names a CPU that never
    // stops. This one ignores the request, as if stuck in an NMI handler.
    #[cfg(feature = "fault-tests")]
    if boot::arguments() == "deaf" && cpu.number() + 1 == cpus::all().len() as u32 {
        hardware::halt()
    }
    cpu.stop.stop();
    hardware::halt()
}

#[unsafe(no_mangle)]
extern "C" fn stop_cpu() -> ! {
    stop_this_cpu()
}

/// Exact stack constructed by irq.S in 64-bit mode. The CPU pushes RSP
/// even without a privilege change. We never return through this frame.
#[repr(C)]
struct Frame {
    cr2: u64,
    rax: u64,
    rbx: u64,
    rcx: u64,
    rdx: u64,
    rbp: u64,
    vector: u64,
    error: u64,
    rip: u64,
    cs: u64,
    flags: u64,
    rsp: u64,
    ss: u64,
}
const _: () = assert!(core::mem::size_of::<Frame>() == 13 * 8);

fn reason(vector: u64) -> &'static str {
    match vector {
        0 => "Divide error",
        1 => "Debug exception",
        2 => "Non-maskable interrupt",
        3 => "Breakpoint",
        4 => "Arithmetic overflow",
        5 => "Bounds check failed",
        6 => "Invalid instruction",
        7 => "Device unavailable",
        8 => "Double fault",
        9 => "Coprocessor segment overrun",
        10 => "Invalid task state",
        11 => "Segment missing",
        12 => "Stack segment fault",
        13 => "General protection fault",
        14 => "Page fault",
        16 => "Floating point exception",
        17 => "Alignment check",
        18 => "Machine check",
        19 => "SIMD floating point exception",
        20 => "Virtualization exception",
        21 => "Control protection exception",
        28 => "Hypervisor injection",
        29 => "VMM communication fault",
        30 => "Security exception",
        256 => "Unexpected interrupt",
        _ => "Reserved CPU exception",
    }
}

// The interrupted console may be mid-update. Use a new descriptor for the
// same device, permanently taking over all framebuffer writes. Only the
// elected reporter gets here, after the other CPUs stop or the wait ends.
struct Report {
    video: Option<Video>,
    x: usize,
    y: usize,
    color: u32,
    bold: bool,
}
impl Report {
    fn begin() -> Self {
        // SAFETY: fatal path only. Never return to the interrupted code.
        unsafe { asm!("cli", options(nostack)) };
        let me = cpus::this();
        let others = || cpus::all().iter().filter(move |c| !core::ptr::eq(**c, me));
        let running = others().filter(|c| c.stop.online()).count();
        // Use only this CPU's elapsed counts. A reporter with a slower
        // clock must never wait for the system-wide maximum to catch up.
        let limit = crate::clock::rate().map_or(EARLY_STOP_COUNTS, |rate| rate.hz());
        let mut start = None;
        let mut last = 0;
        let mut stalled = 0u16;
        let waiting = || {
            // SAFETY: only called if another CPU joined, after TSC discovery.
            let now = unsafe { core::arch::x86_64::_rdtsc() };
            if now == last {
                if stalled == u16::MAX {
                    return false;
                }
                stalled += 1;
            } else {
                last = now;
                stalled = 0;
            }
            now.wrapping_sub(*start.get_or_insert(now)) < limit
        };
        let missing = STOP.stop_others(
            others(),
            |c| &c.stop,
            |c| {
                apic::nmi(c.apic());
            },
            waiting,
        );
        let _ = writeln!(RawSerial, "REALOS HALTED");
        let video = if boot::has_video() {
            // SAFETY: validated at boot and never unmapped or reclaimed.
            let mut v = unsafe { Video::new(boot::framebuffer()) };
            v.rect(0, 0, v.w, v.h, BG);
            let x = v.w / 18;
            v.rect(x, v.ch, x.min(60), 4, RED);
            v.rect(x + x.min(60), v.ch, v.w - x * 2 - x.min(60), 1, 0x3b354e);
            Some(v)
        } else {
            None
        };
        let mut r = Self {
            video,
            x: 0,
            y: 0,
            color: WHITE,
            bold: false,
        };
        r.line(2, RED, true, format_args!("RealOS    /    KERNEL HALTED"));
        let (n, total) = (me.number(), running + 1);
        match (running, missing) {
            (0, _) => r.line(17, MUTED, false, format_args!("CPU       {n} of {total}")),
            (_, 0) => r.line(
                17,
                MUTED,
                false,
                format_args!("CPU       {n} of {total}    /    other CPUs stopped: {running}"),
            ),
            _ => r.line(
                17,
                GOLD,
                false,
                format_args!(
                    "CPU       {n} of {total}    /    other CPUs that did not stop: {missing}"
                ),
            ),
        }
        r
    }
    fn line(&mut self, row: usize, color: u32, bold: bool, args: fmt::Arguments<'_>) {
        let _ = writeln!(RawSerial, "{args}");
        if let Some(v) = &self.video {
            self.x = v.w / 18;
            self.y = row * v.ch;
            self.color = color;
            self.bold = bold;
            let _ = self.write_fmt(args);
        }
    }
    fn finish(mut self) -> ! {
        // The running thread's slot and atomics. No lock is taken.
        if let Some((id, name)) = threads::describe() {
            self.line(14, MUTED, false, format_args!("Thread    {id} ({name})"));
        }
        self.line(
            15,
            MUTED,
            false,
            format_args!("Stage     {}", boot::current()),
        );
        self.line(
            16,
            MUTED,
            false,
            format_args!(
                "Build     {}   /   {:016x}   /   {}",
                env!("REALOS_VERSION"),
                boot::build_id(),
                Uptime(crate::clock::uptime())
            ),
        );
        self.line(
            19,
            GOLD,
            false,
            format_args!("Photograph this screen before restarting."),
        );
        let _ = writeln!(RawSerial, "REPORT COMPLETE");
        // A disposable VM checks that a later failure only stops its CPU.
        #[cfg(feature = "fault-tests")]
        if boot::arguments() == "second" {
            // SAFETY: the reporter never returns to any interrupted code.
            unsafe { asm!("ud2", options(noreturn)) }
        }
        hardware::halt()
    }
}
struct Uptime(Option<core::time::Duration>);
impl fmt::Display for Uptime {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self.0 {
            Some(d) => write!(f, "{}.{:03} s", d.as_secs(), d.subsec_millis()),
            None => f.write_str("before the clock"),
        }
    }
}
impl Write for Report {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if let Some(v) = &mut self.video {
            for c in s.bytes() {
                if self.x + v.cw > v.w - v.w / 18 {
                    return Err(fmt::Error);
                }
                v.glyph(
                    self.x,
                    self.y,
                    if c.is_ascii_graphic() { c } else { b' ' },
                    self.color,
                    BG,
                    self.bold,
                );
                self.x += v.cw;
            }
        }
        Ok(())
    }
}

#[unsafe(no_mangle)]
extern "C" fn fatal_exception(f: &Frame) -> ! {
    let mut r = Report::begin();
    r.line(
        4,
        WHITE,
        true,
        format_args!("{}    /    vector {}", reason(f.vector), f.vector),
    );
    if f.vector == 14 {
        let access = if f.error & 16 != 0 {
            "execute"
        } else if f.error & 2 != 0 {
            "write"
        } else {
            "read"
        };
        let kernel = cpus::this().stacks()[0];
        let cause = if (kernel.bottom - 4096..kernel.bottom).contains(&f.cr2) {
            "Kernel stack guard hit"
        } else if threads::guard_owner(f.cr2).is_some() {
            "Thread stack guard hit"
        } else if f.error & 8 != 0 {
            "Invalid page table entry"
        } else if f.error & 1 == 0 {
            "Page not mapped"
        } else {
            "Permission denied"
        };
        r.line(
            5,
            GOLD,
            false,
            format_args!("Failed to {access} memory. {cause}."),
        );
        r.line(
            6,
            WHITE,
            true,
            format_args!("Address   {:#018x}   (CR2)", f.cr2),
        );
    } else if f.vector == 8 {
        r.line(
            5,
            GOLD,
            false,
            format_args!("The CPU failed while delivering another exception."),
        );
        r.line(6, WHITE, true, format_args!("Last CR2  {:#018x}", f.cr2));
    } else if f.vector == 6 {
        r.line(
            5,
            GOLD,
            false,
            format_args!("The CPU could not execute this instruction."),
        );
    }
    r.line(
        8,
        WHITE,
        false,
        format_args!("RIP  {:#018x}     RSP  {:#018x}", f.rip, f.rsp),
    );
    r.line(
        9,
        WHITE,
        false,
        format_args!("RAX  {:#018x}     RBX  {:#018x}", f.rax, f.rbx),
    );
    r.line(
        10,
        WHITE,
        false,
        format_args!("RCX  {:#018x}     RDX  {:#018x}", f.rcx, f.rdx),
    );
    r.line(
        11,
        WHITE,
        false,
        format_args!("RBP  {:#018x}     ERR  {:#018x}", f.rbp, f.error),
    );
    r.line(
        12,
        WHITE,
        false,
        format_args!(
            "RFLAGS  {:#010x}   CS  {:#06x}   SS  {:#06x}",
            f.flags, f.cs, f.ss
        ),
    );
    // Identify the storage of the actual hardware frame independently of
    // the vector. The reporter itself runs on another stack in irq.S.
    let at = core::ptr::from_ref(f) as u64;
    if let Some(id) = threads::stack_owner(at) {
        r.line(13, MUTED, false, format_args!("Entry stack    Thread {id}"));
    }
    let reporter = descriptors::stacks()[5];
    let own = cpus::this().stacks();
    for (i, stack) in own.iter().chain([&reporter]).enumerate() {
        if at >= stack.bottom && at + size_of::<Frame>() as u64 <= stack.top {
            if (1..=4).contains(&i) {
                r.line(
                    13,
                    MUTED,
                    false,
                    format_args!("Entry stack    {} (IST {i})", stack.name),
                );
            } else {
                r.line(
                    13,
                    MUTED,
                    false,
                    format_args!("Entry stack    {}", stack.name),
                );
            }
        }
    }
    r.finish()
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    // SAFETY: this CPU never runs the interrupted code again.
    unsafe { asm!("cli", options(nostack)) };
    if !elect_reporter() {
        stop_cpu();
    }
    // SAFETY: preserve the PanicInfo and all its backing data on the old
    // stack. The dedicated, 16-byte-aligned reporter stack is never freed,
    // and only the elected reporter uses it.
    unsafe {
        asm!("lea rsp, [rip + emergency_stack_top]", "call {report}", "ud2",
             report = sym panic_report, in("rdi") info, options(noreturn));
    }
}

extern "C" fn panic_report(info: &PanicInfo) -> ! {
    let mut r = Report::begin();
    r.line(4, WHITE, true, format_args!("Rust kernel panic"));
    r.line(6, GOLD, false, format_args!("{}", info.message()));
    if let Some(location) = info.location() {
        r.line(
            8,
            WHITE,
            false,
            format_args!("File      {}", location.file()),
        );
        r.line(
            9,
            WHITE,
            false,
            format_args!(
                "Line      {}   Column  {}",
                location.line(),
                location.column()
            ),
        );
    }
    r.finish()
}

// Only the dedicated QEMU test build understands this request. The regular
// kernel has no fault-injection command or boot switch.
#[cfg(feature = "fault-tests")]
pub fn test_early_panic() {
    if boot::arguments().as_bytes() == b"early" {
        panic!("Console has not started yet");
    }
}

#[cfg(feature = "fault-tests")]
pub fn exercise(memory: &mut crate::memory::Memory) {
    match boot::arguments().as_bytes() {
        // Return to the shell so the sharing test can exercise failures.
        b"heap-check" | b"clock-check" | b"clock-skew" | b"cpu-failures" => (),
        // A thread overflows its stack once the shell waits for a key.
        b"thread-stack" => crate::threads::fault(memory, false),
        b"thread-lock" => crate::threads::fault(memory, true),
        b"panic" | b"deaf" => panic!("Diagnostic test panic"),
        // Another CPU fails while this one waits for a key.
        b"cpu-panic" => crate::cpus::fail_elsewhere(),
        // The report then faults. The fault must lose the election.
        b"second" => panic!("First of two failures"),
        // SAFETY: terminal CPU exception tests, only in disposable guests.
        b"invalid" => unsafe { asm!("ud2", options(noreturn)) },
        b"page" | b"double" => unsafe {
            asm!("xor eax, eax", "mov rax, [rax]", "ud2", options(noreturn))
        },
        // The test fails with UD2 if a guard or permission was lost.
        b"stack" => unsafe {
            asm!(
                "cli",
                "lea rsp, [rip + kernel_bottom]",
                "push rax",
                "ud2",
                options(noreturn)
            )
        },
        b"write" => unsafe {
            asm!(
                "mov byte ptr [rip + text_start], 0",
                "ud2",
                options(noreturn)
            )
        },
        b"tables" => unsafe {
            asm!(
                "mov byte ptr [rip + tables_start], 0",
                "ud2",
                options(noreturn)
            )
        },
        b"execute" => unsafe { asm!("cli", "push 0x0b0f", "jmp rsp", options(noreturn)) },
        // Writing one byte past the heap window must hit the guard page.
        b"heap" => unsafe {
            asm!("mov byte ptr [{end}], 0", "ud2", end = in(reg) crate::heap::end(),
                 options(noreturn))
        },
        // A failed infallible allocation must reach the reporter.
        b"oom" => {
            let huge = alloc::vec::Vec::<u8>::with_capacity(1 << 30);
            core::hint::black_box(huge);
            panic!("Allocation unexpectedly succeeded")
        }
        b"alias" => {
            let (_, physical) = boot::image();
            let alias = boot::direct_map() + physical;
            unsafe { asm!("mov rax, [{addr}]", "ud2", addr = in(reg) alias, options(noreturn)) }
        }
        _ => panic!("Missing fault test selector"),
    }
}
