//! Plan PC power transitions. kernel/power.rs performs each register access.
use crate::acpi::{AcpiMode, ResetRegister, SoftOff};

// ACPI 6.6 sections 4.8.2.5 and 4.8.3.2.1. ACPI-only systems always
// report SCI_EN set. Never presume ownership if no mode switch exists.
pub const SCI_EN: u16 = 1;
pub const SLP_EN: u16 = 1 << 13;
const SLP_TYP: u16 = 7 << 10;
const GBL_RLS: u16 = 1 << 2;

/// ACPI 6.6 section 4.8.1. Each bit, including SCI_EN, can live in
/// either block. All ones from either port also makes the result all ones,
/// which callers reject as unavailable.
pub fn read_control(s: SoftOff, mut read: impl FnMut(u16) -> u16) -> u16 {
    let a = read(s.a.control);
    a | s.b.map_or(0, |b| read(b.control))
}

pub fn mode_switch(control: u16, mode: Option<AcpiMode>) -> Result<Option<AcpiMode>, &'static str> {
    if control == u16::MAX {
        return Err("PM1 control port unavailable");
    }
    if control & SCI_EN != 0 {
        return Ok(None);
    }
    match mode {
        Some(m) if m.disable != 0 && m.disable != m.enable => Ok(Some(m)),
        _ => Err("legacy mode without a reversible ACPI switch"),
    }
}

/// Keep the unrelated bits of the combined PM1 control value. Never replay
/// either write-only trigger (global lock release and sleep enable), as
/// ACPICA clears ACPI_PM1_CONTROL_WRITEONLY_BITS after every read.
pub fn sleep_control(control: u16, sleep_type: u8) -> u16 {
    (control & !(GBL_RLS | SLP_TYP | SLP_EN)) | (u16::from(sleep_type) << 10)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Restart {
    /// Write the FADT reset value to its system I/O register.
    Acpi(ResetRegister),
    /// Pulse the reset line through the keyboard controller.
    I8042,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The shell argument names no known method.
    Usage,
    /// The firmware provides no usable ACPI reset register.
    NoAcpi(&'static str),
}

/// At most one attempt per method, in order.
#[derive(Debug)]
pub struct Plan {
    steps: [Restart; 2],
    len: usize,
}
impl Plan {
    pub fn steps(&self) -> &[Restart] {
        &self.steps[..self.len]
    }
}

/// By default Linux v6.18 arch/x86/kernel/reboot.c tries the ACPI register
/// (BOOT_ACPI) before the keyboard controller (BOOT_KBD). The shell only
/// starts after the i8042 handshake, so that fallback is always present.
/// `choice` is the shell argument: empty, `acpi` or `i8042`.
pub fn plan(acpi: Result<ResetRegister, &'static str>, choice: &str) -> Result<Plan, Refusal> {
    let only = |step| Plan {
        steps: [step; 2],
        len: 1,
    };
    match (choice, acpi) {
        ("", Ok(register)) => Ok(Plan {
            steps: [Restart::Acpi(register), Restart::I8042],
            len: 2,
        }),
        ("" | "i8042", _) => Ok(only(Restart::I8042)),
        ("acpi", Ok(register)) => Ok(only(Restart::Acpi(register))),
        ("acpi", Err(reason)) => Err(Refusal::NoAcpi(reason)),
        _ => Err(Refusal::Usage),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const CF9: ResetRegister = ResetRegister {
        port: 0xcf9,
        value: 6,
    };

    #[test]
    fn mode_check_includes_the_second_pm1_block() {
        let a = crate::acpi::Pm1 {
            control: 1,
            status: None,
            sleep_type: 5,
        };
        let b = crate::acpi::Pm1 { control: 2, ..a };
        let s = SoftOff {
            a,
            b: Some(b),
            mode: None,
        };
        let control = read_control(s, |port| if port == 1 { 0x80 } else { SCI_EN });
        assert_eq!(control, 0x81);
        assert_eq!(mode_switch(control, None), Ok(None));
        let floating = read_control(s, |port| if port == 1 { SCI_EN } else { u16::MAX });
        assert!(mode_switch(floating, None).is_err());
        assert_eq!(read_control(SoftOff { b: None, ..s }, |port| port), 1);
    }

    #[test]
    fn shutdown_requires_ownership_and_preserves_control_bits() {
        let mode = AcpiMode {
            port: 0xb2,
            enable: 0xf1,
            disable: 0xf0,
        };
        assert!(mode_switch(0, None).is_err());
        assert!(mode_switch(0xffff, Some(mode)).is_err());
        assert!(mode_switch(0, Some(AcpiMode { disable: 0, ..mode })).is_err());
        assert_eq!(mode_switch(0, Some(mode)), Ok(Some(mode)));
        assert_eq!(mode_switch(1, None), Ok(None));
        assert_eq!(sleep_control(0x8001 | GBL_RLS | SLP_EN, 5), 0x9401);
        assert_eq!(sleep_control(0x42 | SLP_TYP, 2), 0x0842);
    }

    #[test]
    fn acpi_first_then_keyboard_controller() {
        let p = plan(Ok(CF9), "").unwrap();
        assert_eq!(p.steps(), [Restart::Acpi(CF9), Restart::I8042]);
        let p = plan(Err("FADT reset flag clear"), "").unwrap();
        assert_eq!(p.steps(), [Restart::I8042]);
    }

    #[test]
    fn explicit_methods() {
        assert_eq!(plan(Ok(CF9), "acpi").unwrap().steps(), [Restart::Acpi(CF9)]);
        assert_eq!(plan(Ok(CF9), "i8042").unwrap().steps(), [Restart::I8042]);
        assert_eq!(
            plan(Err("no RSDP"), "acpi").unwrap_err(),
            Refusal::NoAcpi("no RSDP")
        );
        for choice in ["now", "ACPI", "acpi i8042", "-f"] {
            assert_eq!(plan(Ok(CF9), choice).unwrap_err(), Refusal::Usage);
        }
    }
}
