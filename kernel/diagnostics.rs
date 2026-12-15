//! Hardware reports and interactive checks. CPU flags describe the hardware exposed to this guest,
//! not which extensions a kernel task may use. See docs/REFERENCES.md.
use crate::{
    boot,
    console::{Console, Ink},
    hardware,
};
use core::{
    arch::x86_64::{__cpuid, __cpuid_count},
    fmt::Write,
};
use limine::memory_map::EntryType;
use realos::{Key, Keyboard};

fn text(bytes: &[u8]) -> &str {
    core::str::from_utf8(bytes)
        .unwrap_or("unknown")
        .trim_matches([' ', '\0'])
}

pub fn cpu(c: &mut Console) {
    let base = __cpuid(0);
    let mut vendor = [0; 12];
    for (chunk, word) in vendor
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip([base.ebx, base.edx, base.ecx])
    {
        chunk.copy_from_slice(&word.to_le_bytes());
    }
    let _ = writeln!(c, "CPU vendor   {}", text(&vendor));
    let extended = __cpuid(0x80000000).eax;
    if extended >= 0x80000004 {
        let mut brand = [0; 48];
        for (i, chunk) in brand.as_chunks_mut::<16>().0.iter_mut().enumerate() {
            let b = __cpuid(0x80000002 + i as u32);
            for (dst, value) in chunk
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip([b.eax, b.ebx, b.ecx, b.edx])
            {
                dst.copy_from_slice(&value.to_le_bytes());
            }
        }
        let _ = writeln!(c, "Model        {}", text(&brand));
    }
    if base.eax >= 1 {
        let f = __cpuid(1);
        let extra = if base.eax >= 7 {
            __cpuid_count(7, 0).ebx
        } else {
            0
        };
        let _ = write!(c, "CPUID flags ");
        for (reg, bit, label) in [
            (f.edx, 26, "SSE2"),
            (f.ecx, 20, "SSE4.2"),
            (f.ecx, 25, "AES"),
            (f.ecx, 28, "AVX"),
            (extra, 5, "AVX2"),
            (extra, 16, "AVX512F"),
            (extra, 8, "BMI2"),
        ] {
            if reg & (1 << bit) != 0 {
                let _ = write!(c, " {label}");
            }
        }
        let _ = writeln!(c);
    }
}

fn kind(t: EntryType) -> &'static str {
    match t {
        EntryType::USABLE => "Usable",
        boot::RESERVED_MAPPED => "Reserved mapped",
        EntryType::RESERVED => "Reserved",
        EntryType::ACPI_RECLAIMABLE => "ACPI reclaimable",
        EntryType::ACPI_NVS => "ACPI NVS",
        EntryType::BAD_MEMORY => "Bad memory",
        EntryType::BOOTLOADER_RECLAIMABLE => "Bootloader",
        EntryType::EXECUTABLE_AND_MODULES => "Kernel and modules",
        EntryType::FRAMEBUFFER => "Framebuffer",
        _ => "Unknown",
    }
}

pub fn memory(c: &mut Console, frames: &crate::memory::Memory) {
    let _ = writeln!(c, "Boot memory map    {} ranges", boot::map().len());
    for t in [
        EntryType::USABLE,
        EntryType::BOOTLOADER_RECLAIMABLE,
        EntryType::EXECUTABLE_AND_MODULES,
        EntryType::FRAMEBUFFER,
        EntryType::ACPI_RECLAIMABLE,
        EntryType::ACPI_NVS,
    ] {
        let size: u64 = boot::map()
            .iter()
            .filter(|e| e.entry_type == t)
            .map(|e| e.length)
            .sum();
        let _ = writeln!(c, "{:<20} {:>10} KiB", kind(t), size / 1024);
    }
    c.text(
        Ink::Dim,
        "Boot-time ranges. Use memmap for physical addresses.\n",
    );
    frames.status(c);
}

pub fn memmap(c: &mut Console, args: &str) {
    const PAGE: usize = 5;
    let map = boot::map();
    let pages = map.len().div_ceil(PAGE);
    let page = if args.is_empty() {
        1
    } else {
        args.parse().unwrap_or(0)
    };
    if !(1..=pages).contains(&page) {
        let _ = writeln!(c, "Choose a memmap page from 1 to {pages}.");
        return;
    }
    let _ = writeln!(c, "Physical memory    page {page}/{pages}");
    c.text(Ink::Dim, "Base address        Length (bytes)      Type\n");
    for entry in map.iter().skip((page - 1) * PAGE).take(PAGE) {
        let _ = writeln!(
            c,
            "{:#018x}  {:#018x}  {}",
            entry.base,
            entry.length,
            kind(entry.entry_type)
        );
    }
    if page < pages {
        let _ = writeln!(c, "Next page    memmap {}", page + 1);
    }
}

pub fn display(c: &mut Console) {
    let fb = boot::framebuffer();
    let _ = writeln!(
        c,
        "Framebuffer  {} x {}  /  {} bpp",
        fb.width(),
        fb.height(),
        fb.bpp()
    );
    let _ = writeln!(c, "Row pitch    {} bytes", fb.pitch());
    let _ = writeln!(
        c,
        "RGB shifts   {} / {} / {} bits",
        fb.red_mask_shift(),
        fb.green_mask_shift(),
        fb.blue_mask_shift()
    );
    let (cw, ch) = (c.video.cw, c.video.ch);
    let _ = writeln!(c, "Console cell {cw} x {ch} pixels");
}

pub fn keytest(c: &mut Console, kb: &mut Keyboard) {
    c.text(
        Ink::Heading,
        "Keyboard test    /    Esc returns to the shell\n",
    );
    show_keys(c, kb, hardware::next);
}

/// Run before interrupt routing. This still works if the PIT or IRQ1 fails.
pub fn keyboard_check(c: &mut Console, machine: &crate::platform::Discovery) -> ! {
    c.background("Keyboard check    /    Restart to leave");
    c.text(Ink::Prompt, "RealOS");
    c.text(Ink::Heading, "    /    Keyboard check");
    c.text(Ink::Dim, concat!("    v", env!("REALOS_VERSION"), "\n"));
    let _ = writeln!(
        c,
        "Build {:016x}    Polling without interrupts\n",
        boot::build_id()
    );
    crate::platform::describe(c, machine);
    c.flush();
    hardware::init_keyboard(machine, false);
    c.text(Ink::Prompt, "\nKeyboard acknowledged scanning.\n");
    c.text(
        Ink::Heading,
        "Try the A key and the arrows. Esc stops the test.\n\n",
    );
    show_keys(c, &mut Keyboard::default(), hardware::read_keyboard);
    c.flush();
    hardware::halt()
}

fn show_keys(c: &mut Console, kb: &mut Keyboard, read: fn() -> Option<u8>) {
    c.flush();
    loop {
        let Some(raw) = read() else {
            core::hint::spin_loop();
            continue;
        };
        let key = kb.decode(raw);
        if key == Some(Key::Cancel) {
            break;
        }
        let state = match raw {
            0xe0 | 0xe1 => "prefix",
            0x80.. => "up",
            _ => "down",
        };
        let _ = write!(c, "0x{raw:02x}    {state:<8}");
        match key {
            Some(Key::Text(b' ')) => c.text(Ink::Accent, "Space"),
            Some(Key::Text(ch)) => {
                let _ = write!(c, "{}", ch as char);
            }
            Some(action) => {
                let _ = write!(c, "{action:?}");
            }
            None => {}
        }
        let _ = writeln!(c);
        c.flush();
    }
    c.text(Ink::Dim, "Keyboard test ended.\n");
}
