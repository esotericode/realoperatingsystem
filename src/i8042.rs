//! Boot-time PC keyboard handshake. See ACPI 6.6 IA-PC boot flags, Linux
//! v6.18 i8042_controller_init (stable control byte), and docs/REFERENCES.md.
//! Keep this independent of port I/O so the firmware mismatch can be tested.
use core::fmt;

pub trait Ports {
    fn status(&mut self) -> u8;
    fn read(&mut self) -> u8;
    fn command(&mut self, byte: u8);
    fn write(&mut self, byte: u8);
}

const OUTPUT: u8 = 1;
const BUSY: u8 = 2;
const AUX_OR_ERROR: u8 = 0xe0;
const POLLS: usize = 100_000;

#[derive(Debug)]
pub struct Failure(&'static str, u8);
impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "i8042 {} ({:#04x})", self.0, self.1)
    }
}
type Result<T> = core::result::Result<T, Failure>;

fn wait(io: &mut impl Ports, mask: u8, value: u8, phase: &'static str) -> Result<u8> {
    let mut status = 0;
    for _ in 0..POLLS {
        status = io.status();
        if status == 0xff {
            return Err(Failure("status port unavailable", status));
        }
        if status & mask == value {
            return Ok(status);
        }
        core::hint::spin_loop();
    }
    Err(Failure(phase, status))
}

fn command(io: &mut impl Ports, command: u8) -> Result<()> {
    wait(io, BUSY, 0, "command timeout")?;
    io.command(command);
    Ok(())
}

fn drain(io: &mut impl Ports) -> Result<()> {
    for _ in 0..256 {
        let status = wait(io, BUSY, 0, "busy before drain")?;
        if status & OUTPUT == 0 {
            return Ok(());
        }
        io.read();
    }
    Err(Failure("output stuck", io.status()))
}

fn config(io: &mut impl Ports) -> Result<u8> {
    let mut last = None;
    for _ in 0..10 {
        command(io, 0x20)?;
        let status = wait(io, OUTPUT, OUTPUT, "config read timeout")?;
        let byte = io.read();
        if status & AUX_OR_ERROR == 0 && byte != 0xff {
            if last == Some(byte) {
                return Ok(byte);
            }
            last = Some(byte);
        } else {
            last = None;
        }
    }
    Err(Failure("unstable config", io.status()))
}

/// A clear FADT bit doesn't rule out the Latitude's EC-backed keyboard.
/// On a PC-compatible machine first require a responding status port and
/// repeatable control-byte reads. Never reset the controller or the laptop.
pub fn start(
    io: &mut impl Ports,
    advertised: Option<bool>,
    pc_compatible: bool,
    irq: bool,
) -> Result<()> {
    if advertised == Some(false) && !pc_compatible {
        return Err(Failure("not advertised on non-PC platform", 0));
    }
    let status = wait(io, BUSY, 0, "initial status timeout")?;
    if advertised == Some(false) && status == 0 {
        return Err(Failure("status port inactive", status));
    }
    drain(io)?;
    // Establish communication before changing either port's state.
    config(io)?;
    command(io, 0xad)?;
    command(io, 0xa7)?;
    drain(io)?;
    let old = config(io)?;
    // Leave AUX disabled. Translate set 2 to set 1, IRQ1 only in the shell.
    command(io, 0x60)?;
    wait(io, BUSY, 0, "config write timeout")?;
    io.write((old & !0x03) | 0x40 | u8::from(irq));
    command(io, 0xae)?;

    // A release from the boot menu can arrive before the scanning ACK.
    // Ignore bounded stale input and AUX bytes. Resend only on explicit FE.
    for _ in 0..3 {
        wait(io, BUSY, 0, "scan command timeout")?;
        io.write(0xf4);
        for index in 0..32 {
            let status = wait(io, OUTPUT, OUTPUT, "scan ACK timeout")?;
            let reply = io.read();
            if status & AUX_OR_ERROR == 0 {
                match reply {
                    0xfa => return Ok(()),
                    0xfe => break,
                    0xfc | 0xfd | 0xff => return Err(Failure("keyboard error", reply)),
                    _ => {}
                }
            }
            if index == 31 {
                return Err(Failure("unexpected scan reply", reply));
            }
        }
    }
    Err(Failure("scanning not acknowledged", io.status()))
}

/// Pulse the CPU reset line through output port bit 0 with controller
/// command 0xFE. Linux v6.18 arch/x86/kernel/reboot.c (BOOT_KBD) waits for
/// an empty input buffer before each of its attempts. Ok means only that
/// the controller accepted the command. The caller checks for the reset.
pub fn pulse_reset(io: &mut impl Ports) -> Result<()> {
    command(io, 0xfe)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{collections::VecDeque, vec::Vec};

    #[derive(Default)]
    struct Controller {
        idle: u8,
        config: u8,
        unstable: bool,
        pending: VecDeque<u8>,
        replies: VecDeque<u8>,
        commands: Vec<u8>,
        writes: Vec<u8>,
    }
    impl Ports for Controller {
        fn status(&mut self) -> u8 {
            self.idle | u8::from(!self.pending.is_empty())
        }
        fn read(&mut self) -> u8 {
            self.pending.pop_front().unwrap()
        }
        fn command(&mut self, cmd: u8) {
            self.commands.push(cmd);
            match cmd {
                0x20 => {
                    self.pending.push_back(self.config);
                    if self.unstable {
                        self.config ^= 1;
                    }
                }
                0xad => self.config |= 0x10,
                0xa7 => self.config |= 0x20,
                0xae => self.config &= !0x10,
                0x60 | 0xfe => {}
                _ => panic!("unexpected controller command"),
            }
        }
        fn write(&mut self, byte: u8) {
            self.writes.push(byte);
            if self.commands.last() == Some(&0x60) {
                self.config = byte;
            } else {
                assert_eq!(byte, 0xf4);
                // Release of Enter from firmware arrives before the ACK.
                self.pending.push_back(0x9c);
                if let Some(reply) = self.replies.pop_front() {
                    self.pending.push_back(reply);
                }
            }
        }
    }

    #[test]
    fn latitude_clear_flag_responding_controller() {
        for irq in [true, false] {
            let mut io = Controller {
                idle: 4,
                config: 0x07,
                replies: [0xfe, 0xfa].into(),
                ..Controller::default()
            };
            start(&mut io, Some(false), true, irq).unwrap();
            assert_eq!(
                io.commands,
                [0x20, 0x20, 0xad, 0xa7, 0x20, 0x20, 0x60, 0xae]
            );
            assert_eq!(io.writes, [0x74 | u8::from(irq), 0xf4, 0xf4]);
            assert!(io.pending.is_empty());
        }
    }

    #[test]
    fn missing_or_unresponsive_ports_are_left_alone() {
        for (status, pc) in [(0xff, true), (0, true), (2, true), (4, false)] {
            let mut io = Controller {
                idle: status,
                ..Controller::default()
            };
            assert!(start(&mut io, Some(false), pc, true).is_err());
            assert!(io.commands.is_empty() && io.writes.is_empty());
        }
    }

    #[test]
    fn unstable_config_stops_before_reprogramming() {
        let mut io = Controller {
            idle: 4,
            unstable: true,
            ..Controller::default()
        };
        assert!(start(&mut io, Some(false), true, true).is_err());
        assert_eq!(io.commands, [0x20; 10]);
        assert!(io.writes.is_empty());
    }

    #[test]
    fn reset_pulse_waits_for_an_empty_input_buffer() {
        let mut io = Controller {
            idle: 4,
            ..Controller::default()
        };
        pulse_reset(&mut io).unwrap();
        assert_eq!(io.commands, [0xfe]);
        // Absent, or never ready for a command. Send nothing.
        for idle in [0xff, 2] {
            let mut io = Controller {
                idle,
                ..Controller::default()
            };
            assert!(pulse_reset(&mut io).is_err());
            assert!(io.commands.is_empty());
        }
    }

    #[test]
    fn cannot_succeed_without_keyboard_ack() {
        for replies in [VecDeque::new(), [0xfe; 3].into(), [0xfc].into()] {
            let mut io = Controller {
                idle: 4,
                replies,
                ..Controller::default()
            };
            assert!(start(&mut io, Some(true), true, true).is_err());
            assert!(io.writes.len() <= 4);
        }
    }
}
