//! x86 interrupt delivery on the boot processor. Intel SDM vol. 3, APIC
//! and x2APIC chapters. I/O APIC selector/data and redirection register
//! layout follow Intel 82093AA sections 3.1 and 3.2.
use crate::memory::Memory;
use core::{
    arch::{asm, x86_64::__cpuid},
    ptr,
    sync::atomic::{AtomicUsize, Ordering},
};
use realos::acpi::{Platform, Route};

// 0 uses PIC; 1 selects x2APIC MSRs; otherwise an xAPIC virtual base.
const X2: usize = 1;
static LOCAL: AtomicUsize = AtomicUsize::new(0);

pub fn name() -> &'static str {
    match LOCAL.load(Ordering::Acquire) {
        0 => "8259 PIC",
        X2 => "x2APIC + I/O APIC",
        _ => "xAPIC + I/O APIC",
    }
}

fn rdmsr(id: u32) -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: module-private. Only use architectural MSRs after checking
    // the corresponding CPU capabilities and current APIC mode.
    unsafe {
        asm!("rdmsr", in("ecx")id,out("eax")low,out("edx")high,options(nostack,preserves_flags));
    }
    u64::from(low) | (u64::from(high) << 32)
}

#[derive(Clone, Copy)]
struct Local(usize);
impl Local {
    // SAFETY: non-X2 bases are mapped UC pages kept for the whole boot.
    // Register offsets are aligned constants from the local APIC layout.
    fn read(self, offset: usize) -> u32 {
        if self.0 == X2 {
            rdmsr(0x800 + (offset >> 4) as u32) as u32
        } else {
            unsafe { ptr::with_exposed_provenance::<u32>(self.0 + offset).read_volatile() }
        }
    }
    fn write(self, offset: usize, value: u32) {
        if self.0 == X2 {
            // SAFETY: only writable x2APIC registers, high word always 0.
            unsafe {
                asm!("wrmsr",in("ecx") (0x800+(offset>>4) as u32),in("eax")value,in("edx")0u32,options(nostack,preserves_flags));
            }
        } else {
            unsafe {
                ptr::with_exposed_provenance_mut::<u32>(self.0 + offset).write_volatile(value);
            }
        }
    }
}

pub fn acknowledge() -> bool {
    let base = LOCAL.load(Ordering::Acquire);
    if base == 0 {
        return false;
    }
    Local(base).write(0xb0, 0);
    true
}

struct Io(usize);
impl Io {
    // SAFETY: the selector and 32-bit window are in our first UC page.
    // Only used with interrupts disabled during single-CPU setup.
    fn select(&self, index: u32) -> *mut u32 {
        let selector = ptr::with_exposed_provenance_mut::<u32>(self.0);
        unsafe {
            selector.write_volatile(index);
            selector.add(4)
        }
    }
    fn read(&self, index: u32) -> u32 {
        unsafe { self.select(index).read_volatile() }
    }
    fn write(&self, index: u32, value: u32) {
        unsafe {
            self.select(index).write_volatile(value);
        }
    }
}

pub struct Routing {
    io: Io,
    pins: [(u32, u32); 2],
}
impl Routing {
    pub fn enable(self) {
        for (reg, entry) in self.pins {
            self.io.write(reg, entry);
        }
    }
}

/// Prepare both pins, still masked. Failures before the commit leave the
/// previous routing intact, so a PC-compatible guest can use the PIC.
pub fn prepare(p: &Platform, memory: &mut Memory) -> Result<Routing, &'static str> {
    let features = __cpuid(1);
    if features.edx & ((1 << 5) | (1 << 9)) != (1 << 5) | (1 << 9) {
        return Err("no local APIC or MSRs");
    }
    let base = rdmsr(0x1b);
    if base & (1 << 11) == 0 {
        return Err("local APIC disabled");
    }
    let x2 = base & (1 << 10) != 0;
    if x2 && features.ecx & (1 << 21) == 0 {
        return Err("inconsistent x2APIC mode");
    }
    if !x2 && base & 0x000f_ffff_ffff_f000 != p.lapic {
        return Err("local APIC address mismatch");
    }
    if __cpuid(0x80000000).eax < 0x80000001
        || __cpuid(0x80000001).edx & (1 << 20) == 0
        || rdmsr(0xc0000080) & (1 << 11) == 0
    {
        return Err("NX not enabled");
    }
    let owner = |r: Route| {
        p.controllers()
            .iter()
            .filter(|io| io.first <= r.gsi)
            .max_by_key(|io| io.first)
            .ok_or("missing I/O APIC")
    };
    let chip = owner(p.timer)?;
    if chip.address != owner(p.keyboard)?.address {
        return Err("timer and keyboard use different I/O APICs");
    }
    let address = memory.map_controllers(chip.address.into(), (!x2).then_some(p.lapic))?;
    let local = Local(if x2 { X2 } else { address + 4096 });
    let id = if x2 {
        local.read(0x20)
    } else {
        local.read(0x20) >> 24
    };
    if id >= 255 {
        return Err("destination needs interrupt remapping");
    }
    let io = Io(address);
    let version = io.read(1);
    let max_pin = (version >> 16) & 255;
    if max_pin > 119 || version & 255 == 0 || version & 255 == 255 {
        return Err("invalid I/O APIC version");
    }
    let pin = |r: Route, v: u8| {
        let n = r.gsi - chip.first;
        if n > max_pin {
            return Err("interrupt outside I/O APIC range");
        }
        Ok((0x10 + 2 * n, r.entry(v)))
    };
    let pins = [pin(p.timer, 32)?, pin(p.keyboard, 33)?];
    // Disable interrupt delivery from the legacy virtual wire before
    // routing the two devices directly to the BSP. Leave other pins alone.
    const MASK: u32 = 1 << 16;
    for (reg, entry) in pins {
        io.write(reg, MASK);
        io.write(reg + 1, id << 24);
        io.write(reg, entry | MASK);
    }
    local.write(0x350, local.read(0x350) | MASK); // LINT0
    local.write(0x80, 0); // accept all priorities
    local.write(0xf0, 0x1ff); // software enable, vector 255
    LOCAL.store(local.0, Ordering::Release);
    Ok(Routing { io, pins })
}
