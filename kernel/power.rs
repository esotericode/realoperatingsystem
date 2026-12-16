//! Restart or power off the PC after the shell's confirmation. Each
//! request either takes effect or returns after a bounded wait. The shell,
//! its RAM files and the console stay intact so it can report the failure.
//! This module owns the firmware-described ACPI fixed registers: the reset
//! register, PM1 status and control, and the SMI command port. It only
//! touches ports copied from validated FADT fields.
use crate::hardware::{self, Serial, wait};
use core::{arch::asm, fmt::Write, time::Duration};
use realos::{
    acpi::SoftOff,
    i8042::Failure,
    power::{Restart, SCI_EN, SLP_EN, mode_switch, read_control, sleep_control},
};

// Private to this module. Ring 0. Without `nomem`, earlier memory writes,
// including the framebuffer, complete before each access.
fn out8(port: u16, value: u8) {
    unsafe { asm!("out dx, al", in("dx") port, in("al") value, options(nostack, preserves_flags)) }
}
fn out16(port: u16, value: u16) {
    unsafe { asm!("out dx, ax", in("dx") port, in("ax") value, options(nostack, preserves_flags)) }
}
fn in16(port: u16) -> u16 {
    let value: u16;
    unsafe { asm!("in ax, dx", in("dx") port, out("ax") value, options(nostack, preserves_flags)) }
    value
}

/// Ok means the request was sent and the machine is still running.
pub fn restart(step: Restart) -> Result<(), Failure> {
    match step {
        Restart::Acpi(register) => {
            // ACPI 6.6 section 4.8.3.6. The register resets the system.
            out8(register.port, register.value);
            // Linux waits 15 ms because some platforms reset late.
            wait(Duration::from_millis(500), || false);
        }
        Restart::I8042 => {
            // Linux pulses up to ten times. Some controllers miss the first.
            for _ in 0..5 {
                hardware::pulse_reset()?;
                wait(Duration::from_millis(100), || false);
            }
        }
    }
    Ok(())
}

// Write-one-to-clear PM1 status bits that ACPICA clears before sleeping:
// WAK, RTC, SLPBTN, PWRBTN, GBL, BM and TMR status (section 4.8.3.1.1).
const FIXED_STATUS: u16 = 0x8731;

/// Enter S5. Returns only if the machine is still running, with the reason.
/// ACPI 6.6 sections 16.1.7 and 16.3.1. Section 4.8.2.5 has OSPM poll
/// SCI_EN after each mode change. The register writes follow
/// ACPICA acpi_hw_legacy_sleep() in Linux v6.18. Without an AML
/// interpreter RealOS cannot run `_PTS`. S5 discards memory, so there is
/// no cache flush.
pub fn power_off(s: SoftOff) -> &'static str {
    let switch = match mode_switch(read_control(s, in16), s.mode) {
        Ok(switch) => switch,
        Err(reason) => return reason,
    };
    if let Some(mode) = switch {
        out8(mode.port, mode.enable);
        if !wait(Duration::from_secs(3), || {
            let value = read_control(s, in16);
            value != u16::MAX && value & SCI_EN != 0
        }) {
            return "firmware did not enter ACPI mode";
        }
        let _ = writeln!(Serial, "[power] ACPI mode enabled");
    }
    let reason = request_sleep(s);
    // Return the firmware to the mode it chose (section 16.3.4).
    if let Some(mode) = switch {
        out8(mode.port, mode.disable);
        if !wait(Duration::from_secs(3), || {
            read_control(s, in16) & SCI_EN == 0
        }) {
            return "still running in ACPI mode";
        }
    }
    reason
}

fn request_sleep(s: SoftOff) -> &'static str {
    let pm1 = [Some(s.a), s.b];
    let control = read_control(s, in16);
    if control == u16::MAX {
        return "PM1 control port unavailable";
    }
    if control & SCI_EN == 0 {
        return "firmware owns the power registers";
    }
    for p in pm1.iter().flatten() {
        if let Some(status) = p.status {
            out16(status, FIXED_STATUS);
        }
    }
    // ACPICA writes SLP_TYP first, then SLP_TYP with SLP_EN, for hardware
    // that needs them separately.
    for enable in [0, SLP_EN] {
        for p in pm1.iter().flatten() {
            out16(p.control, sleep_control(control, p.sleep_type) | enable);
        }
    }
    wait(Duration::from_secs(1), || false);
    "still running after the request"
}
