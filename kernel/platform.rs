//! Limine revision 4 puts firmware tables in the direct map. Check complete
//! spans for both headers and full tables before creating any byte slices.
use crate::{
    boot,
    clock::Calibration,
    console::{Console, Ink},
    hardware::{self, Serial},
    memory::Memory,
};
use core::{fmt::Write, ptr};
use limine::memory_map::EntryType;
use realos::{
    acpi::{self, Platform, Tables},
    cpu::Processor,
};

pub type Discovery = Result<Platform, &'static str>;
struct Firmware;
impl Tables for Firmware {
    fn read(&self, addr: u64, len: usize) -> Option<&[u8]> {
        let end = addr.checked_add(len as u64)?;
        let mut cursor = addr;
        for e in boot::map() {
            if e.base > cursor {
                break;
            }
            if matches!(
                e.entry_type,
                EntryType::ACPI_RECLAIMABLE | EntryType::ACPI_NVS | boot::RESERVED_MAPPED
            ) {
                cursor = cursor.max(e.base.checked_add(e.length)?);
                if cursor >= end {
                    let base = boot::direct_map().checked_add(addr)?;
                    base.checked_add(len as u64)?;
                    // SAFETY: revision 4 maps the above complete range.
                    // Firmware owns these immutable description tables,
                    // and the allocator permanently excludes their pages.
                    return Some(unsafe {
                        core::slice::from_raw_parts(
                            ptr::with_exposed_provenance(base as usize),
                            len,
                        )
                    });
                }
            }
        }
        None
    }
}
pub fn discover() -> Discovery {
    let root = boot::rsdp_physical().ok_or("no RSDP")?;
    acpi::discover(&Firmware, root)
}
pub fn describe(out: &mut impl Write, platform: &Discovery) {
    describe_tables(out, platform, 8);
}

fn describe_tables(out: &mut impl Write, platform: &Discovery, limit: usize) {
    let p = match platform {
        Ok(p) => p,
        Err(e) => {
            let _ = writeln!(out, "ACPI unavailable    {e}");
            return;
        }
    };
    let root = if p.xsdt { "XSDT" } else { "RSDT" };
    let _ = writeln!(
        out,
        "ACPI {root}    CPUs enabled {}    Running {}",
        p.processors,
        crate::cpus::online()
    );
    let _ = writeln!(out, "Local APIC   {:#010x}", p.lapic);
    for io in p.controllers().iter().take(limit) {
        let _ = writeln!(
            out,
            "I/O APIC {}   {:#010x}   GSI base {}",
            io.id, io.address, io.first
        );
    }
    if p.controllers().len() > limit {
        let _ = writeln!(
            out,
            "             {} more I/O APICs",
            p.controllers().len() - limit
        );
    }
    for (device, route) in [("Timer", p.timer), ("Keyboard", p.keyboard)] {
        let _ = writeln!(
            out,
            "{device:<13}GSI {:<4} {} / {}",
            route.gsi,
            if route.level { "level" } else { "edge" },
            if route.low {
                "active low"
            } else {
                "active high"
            }
        );
    }
    match p.reset {
        Ok(r) => {
            let _ = writeln!(out, "Reset        I/O {:#06x} <- {:#04x}", r.port, r.value);
        }
        Err(e) => {
            let _ = writeln!(out, "Reset        {e}");
        }
    }
    match p.soft_off {
        Ok(s) => {
            let _ = write!(
                out,
                "Power off    PM1a {:#06x} type {}",
                s.a.control, s.a.sleep_type
            );
            if let Some(b) = s.b {
                let _ = write!(out, "   PM1b {:#06x} type {}", b.control, b.sleep_type);
            }
            let _ = writeln!(out);
        }
        Err(e) => {
            let _ = writeln!(out, "Power off    {e}");
        }
    }
    match (p.clock.present, p.clock.century) {
        (false, _) => {
            let _ = writeln!(out, "Clock        no CMOS RTC");
        }
        (true, Some(index)) => {
            let _ = writeln!(out, "Clock        CMOS RTC   century at {index:#04x}");
        }
        (true, None) => {
            let _ = writeln!(out, "Clock        CMOS RTC   no century register");
        }
    }
    let kbd = match p.i8042 {
        Some(true) => "advertised",
        Some(false) => "not advertised",
        None => "unspecified",
    };
    let _ = writeln!(
        out,
        "FADT i8042   {kbd}    Legacy PIC    {}",
        if p.legacy_pic { "yes" } else { "no" }
    );
}

/// First physical boot. Keep the report on screen without activating any
/// interrupt controllers, periodic ticks or the keyboard.
pub fn report(
    c: &mut Console,
    machine: &Discovery,
    memory: &Memory,
    cpu: &Processor,
    clock: &Calibration,
) -> ! {
    c.background("Photograph this screen before restarting");
    c.text(Ink::Prompt, "RealOS");
    c.text(Ink::Heading, "    /    Hardware check");
    c.text(Ink::Dim, concat!("    v", env!("REALOS_VERSION"), "\n"));
    let _ = writeln!(
        c,
        "{}    Build {:016x}    WP + NX",
        boot::firmware(),
        boot::build_id()
    );

    c.text(Ink::Command, "\nProcessor, display and memory\n");
    let _ = writeln!(
        c,
        "Processor      {}",
        cpu.brand().unwrap_or(cpu.vendor_id())
    );
    let _ = writeln!(c, "Monotonic      {}", clock.summary());
    let (w, h) = (c.video.w, c.video.h);
    let _ = writeln!(
        c,
        "Framebuffer    {w} x {h}   32 bpp   {} B/row",
        boot::framebuffer().pitch()
    );
    let _ = writeln!(
        c,
        "Usable RAM     {} MiB at handoff",
        boot::usable_bytes() >> 20
    );
    // Keep the version and build ID on the same screen as the result.
    // If calibration failed, use the three allocator rows for its causes.
    if clock.choice.is_some() {
        memory.status(c);
    } else {
        for note in clock.notes().take(3) {
            c.styled(Ink::Error, format_args!("{note}\n"));
        }
    }

    c.text(Ink::Command, "\nFirmware interrupt routes\n");
    describe_tables(c, machine, 1);
    if machine.is_err() {
        c.text(Ink::Error, "\nCould not read interrupt routes.\n");
    } else if machine.as_ref().is_ok_and(|p| p.i8042 == Some(false)) {
        c.text(
            Ink::Command,
            "\nKeyboard flag clear. Keyboard not tested here.\n",
        );
    } else {
        c.text(Ink::Prompt, "\nHardware check complete.\n");
    }
    c.text(
        Ink::Plain,
        "Stopped before keyboard and timer interrupts.\n",
    );
    c.flush();
    let _ = writeln!(Serial, "[probe] complete");
    hardware::halt()
}
