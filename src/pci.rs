//! PCI configuration space, header type 0 (PCI Local Bus Specification
//! 3.0, section 6.1). The kernel supplies the access method. Only the
//! first 256 bytes are used, which every access method reaches.
use core::fmt;

/// Dword access to a function's configuration space.
pub trait Config {
    /// Read the aligned dword at `offset`.
    fn read(&mut self, at: Address, offset: u8) -> u32;
    /// Write the aligned dword at `offset`.
    fn write(&mut self, at: Address, offset: u8, value: u32);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Address {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
}
impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02x}:{:02x}.{}", self.bus, self.device, self.function)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Function {
    pub at: Address,
    pub vendor: u16,
    pub device: u16,
    /// Base class, subclass and programming interface.
    pub class: u32,
}

/// Mass storage, non-volatile memory controller, NVM Express.
pub const NVME: u32 = 0x01_08_02;

fn function(config: &mut impl Config, at: Address) -> Option<(Function, bool)> {
    let id = config.read(at, 0);
    if id & 0xffff == 0xffff {
        return None;
    }
    let header = (config.read(at, 0x0c) >> 16) as u8;
    let function = Function {
        at,
        vendor: id as u16,
        device: (id >> 16) as u16,
        class: config.read(at, 0x08) >> 8,
    };
    Some((function, header & 0x80 != 0))
}

/// Visit every function on every bus. Absent functions read as all ones.
/// Functions 1-7 exist only behind a multi-function device's function 0.
pub fn scan(config: &mut impl Config, mut visit: impl FnMut(Function)) {
    for bus in 0..=255 {
        for device in 0..32 {
            let at = |function| Address {
                bus,
                device,
                function,
            };
            let Some((first, multi)) = function(config, at(0)) else {
                continue;
            };
            visit(first);
            for f in (1..8).filter(|_| multi) {
                if let Some((other, _)) = function(config, at(f)) {
                    visit(other);
                }
            }
        }
    }
}

/// The address firmware assigned to a memory BAR, 32 or 64 bits wide.
/// The BAR is not sized, since that would briefly move the device.
pub fn memory_bar(config: &mut impl Config, at: Address, index: u8) -> Result<u64, &'static str> {
    if index > 5 {
        return Err("no such BAR");
    }
    let offset = 0x10 + 4 * index;
    let low = config.read(at, offset);
    if low & 1 != 0 {
        return Err("registers are in I/O space");
    }
    let base = u64::from(low & !0xf);
    let address = match (low >> 1) & 3 {
        0 => base,
        2 if index < 5 => u64::from(config.read(at, offset + 4)) << 32 | base,
        _ => return Err("unsupported BAR type"),
    };
    if address == 0 {
        return Err("BAR not assigned by firmware");
    }
    Ok(address)
}

/// Decode memory, allow bus mastering and mask legacy interrupts. The
/// status half of the dword is write-one-to-clear, so write zeros there.
pub fn enable_dma(config: &mut impl Config, at: Address) {
    const MEMORY: u32 = 1 << 1;
    const BUS_MASTER: u32 = 1 << 2;
    const NO_INTX: u32 = 1 << 10;
    let command = config.read(at, 0x04) & 0xffff;
    config.write(at, 0x04, command | MEMORY | BUS_MASTER | NO_INTX);
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{collections::BTreeMap, vec::Vec};

    #[derive(Default)]
    struct Space(BTreeMap<(u8, u8, u8), [u32; 64]>, Vec<(Address, u8, u32)>);
    impl Space {
        fn add(&mut self, bus: u8, device: u8, function: u8, regs: &[(u8, u32)]) {
            let mut space = [0; 64];
            for &(offset, value) in regs {
                space[usize::from(offset / 4)] = value;
            }
            self.0.insert((bus, device, function), space);
        }
    }
    impl Config for Space {
        fn read(&mut self, at: Address, offset: u8) -> u32 {
            self.0
                .get(&(at.bus, at.device, at.function))
                .map_or(!0, |s| s[usize::from(offset / 4)])
        }
        fn write(&mut self, at: Address, offset: u8, value: u32) {
            self.1.push((at, offset, value));
        }
    }

    #[test]
    fn scan_finds_functions_behind_multifunction_devices_only() {
        let mut space = Space::default();
        space.add(0, 0, 0, &[(0, 0x29c0_8086), (8, 0x0600_0002)]);
        // Function 3 of a single-function device is a ghost.
        space.add(0, 0, 3, &[(0, 0x1111_2222)]);
        space.add(0, 0x1f, 0, &[(0, 0x2918_8086), (0x0c, 0x0080_0000)]);
        space.add(0, 0x1f, 2, &[(0, 0x2922_8086), (8, 0x0106_0102)]);
        space.add(0x72, 0, 0, &[(0, 0xa809_144d), (8, 0x0108_0200)]);
        let mut seen = Vec::new();
        scan(&mut space, |f| seen.push(f));
        let found: Vec<_> = seen.iter().map(|f| (f.at.to_string(), f.vendor)).collect();
        use std::string::ToString;
        assert_eq!(
            found,
            [
                ("00:00.0".into(), 0x8086),
                ("00:1f.0".into(), 0x8086),
                ("00:1f.2".into(), 0x8086),
                ("72:00.0".into(), 0x144d),
            ]
        );
        assert_eq!((seen[3].device, seen[3].class), (0xa809, NVME));
    }

    #[test]
    fn bars_decode_without_sizing() {
        let at = Address {
            bus: 0,
            device: 4,
            function: 0,
        };
        let mut space = Space::default();
        space.add(0, 4, 0, &[(0x10, 0xfebf_0004), (0x14, 0x1), (0x18, 0xc001)]);
        assert_eq!(memory_bar(&mut space, at, 0), Ok(0x1_febf_0000));
        assert_eq!(
            memory_bar(&mut space, at, 2),
            Err("registers are in I/O space")
        );
        assert_eq!(
            memory_bar(&mut space, at, 3),
            Err("BAR not assigned by firmware")
        );
        space.add(0, 4, 0, &[(0x10, 0xfebf_0000), (0x24, 0x4)]);
        assert_eq!(memory_bar(&mut space, at, 0), Ok(0xfebf_0000));
        assert_eq!(memory_bar(&mut space, at, 5), Err("unsupported BAR type"));
        assert!(space.1.is_empty(), "decoding never writes");
        space.add(0, 4, 0, &[(0x04, 0x0010_0006)]);
        enable_dma(&mut space, at);
        assert_eq!(space.1, [(at, 4, 0x0406)]);
    }
}
