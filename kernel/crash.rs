//! Terminal error path. No console, heap, locks, input or scheduler required.
use crate::{
    boot, descriptors,
    hardware::{self, Serial},
    video::{BG, GOLD, MUTED, Video, WHITE},
};
use core::{
    arch::asm,
    fmt::{self, Write},
    panic::PanicInfo,
    sync::atomic::{AtomicBool, Ordering},
};

const RED: u32 = 0xff897c;
static REPORTING: AtomicBool = AtomicBool::new(false);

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
// same device, permanently taking over all framebuffer writes on this CPU.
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
        if REPORTING.swap(true, Ordering::AcqRel) {
            hardware::halt();
        }
        let _ = writeln!(Serial, "REALOS HALTED");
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
        r
    }
    fn line(&mut self, row: usize, color: u32, bold: bool, args: fmt::Arguments<'_>) {
        let _ = writeln!(Serial, "{args}");
        if let Some(v) = &self.video {
            self.x = v.w / 18;
            self.y = row * v.ch;
            self.color = color;
            self.bold = bold;
            let _ = self.write_fmt(args);
        }
    }
    fn finish(mut self) -> ! {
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
        let _ = writeln!(Serial, "REPORT COMPLETE");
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
        let stacks = descriptors::stacks();
        let cause = if (stacks[0].bottom - 4096..stacks[0].bottom).contains(&f.cr2) {
            "Kernel stack guard hit"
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
    for (i, stack) in descriptors::stacks().iter().enumerate() {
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
    // SAFETY: preserve the PanicInfo and all its backing data on the old
    // stack. The dedicated, 16-byte-aligned reporter stack is never freed.
    unsafe {
        asm!("cli", "lea rsp, [rip + emergency_stack_top]", "call {report}", "ud2",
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
pub fn exercise() {
    match boot::arguments().as_bytes() {
        b"panic" => panic!("Diagnostic test panic"),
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
