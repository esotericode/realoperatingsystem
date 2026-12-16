//! The processor check at boot and the `cpu` report. CPUID describes the
//! hardware this kernel sees, which under a hypervisor is the guest's view.
//! The control registers show what RealOS has switched on.
use crate::{
    clock::Calibration,
    console::{Console, Ink},
};
use core::{
    arch::{asm, x86_64::__cpuid_count},
    fmt::{self, Write},
};
use realos::cpu::{Control, Cpuid, Feature, Processor, REQUIRED};

struct Native;
impl Cpuid for Native {
    fn query(&self, leaf: u32, subleaf: u32) -> [u32; 4] {
        let r = __cpuid_count(leaf, subleaf);
        [r.eax, r.ebx, r.ecx, r.edx]
    }
}

pub fn identify() -> Processor {
    Processor::read(&Native)
}

/// CPUs running kernel code. Only the boot CPU runs until processor
/// bring-up (roadmap v0.3 step 4) counts the others as they start.
pub fn online() -> usize {
    1
}

fn rdmsr(id: u32) -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: callers pass only architectural MSRs that this processor
    // implements: IA32_EFER in long mode, IA32_APIC_BASE with a local APIC.
    unsafe {
        asm!("rdmsr", in("ecx") id, out("eax") low, out("edx") high,
            options(nomem, nostack, preserves_flags));
    }
    u64::from(low) | (u64::from(high) << 32)
}

pub fn control(cpu: &Processor) -> Control {
    let (cr0, cr4): (u64, u64);
    // SAFETY: reading control registers in ring 0 has no side effects.
    unsafe {
        asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
    }
    Control {
        cr0,
        cr4,
        efer: rdmsr(0xc000_0080),
        apic_base: cpu.has(Feature::Apic).then(|| rdmsr(0x1b)),
    }
}

/// Feature names separated by commas, wrapped under a 13-column label.
struct List<I>(I);
impl<I: Iterator<Item = &'static str> + Clone> fmt::Display for List<I> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let mut column = 13;
        for (i, name) in self.0.clone().enumerate() {
            if i > 0 {
                f.write_str(",")?;
                if column + name.len() + 2 > 64 {
                    f.write_str("\n             ")?;
                    column = 13;
                } else {
                    f.write_str(" ")?;
                    column += 2;
                }
            }
            f.write_str(name)?;
            column += name.len();
        }
        Ok(())
    }
}

/// Stop with a clear message if the processor lacks a required feature.
/// Runs before paging, which sets NX bits, and before any TSC read.
pub fn check(cpu: &Processor) {
    if cpu.missing().next().is_some() {
        let missing = REQUIRED.into_iter().filter(|f| !cpu.has(*f));
        panic!(
            "Processor lacks {}. RealOS requires {}.",
            List(missing.map(Feature::name)),
            List(REQUIRED.iter().map(|f| f.name()))
        );
    }
}

/// The `cpu` command.
pub fn report(c: &mut Console, clock: &Calibration) {
    let cpu = identify();
    let control = control(&cpu);
    let _ = writeln!(c, "CPU vendor   {}", cpu.vendor_id());
    if let Some(brand) = cpu.brand() {
        let _ = writeln!(c, "Model        {brand}");
    }
    if let Some(name) = cpu.hypervisor() {
        let _ = writeln!(c, "Hypervisor   {name}");
    }
    instructions(c);
    let _ = writeln!(
        c,
        "Required     {}",
        List(REQUIRED.iter().map(|f| f.name()))
    );
    let optional = || Feature::ALL.into_iter().filter(|f| !REQUIRED.contains(f));
    let on = |f: &Feature| cpu.has(*f) && control.enabled(*f) == Some(true);
    let wp = control.write_protect().then_some("write protection");
    let switched = core::iter::once(Feature::Nx)
        .filter(|f| control.enabled(*f) == Some(true))
        .chain(optional().filter(on))
        .map(Feature::name)
        .chain(wp);
    let _ = writeln!(c, "Switched on  {}", List(switched));
    let present = optional()
        .filter(|f| cpu.has(*f) && !on(f))
        .map(Feature::name);
    if present.clone().next().is_some() {
        let _ = writeln!(c, "Present      {}", List(present));
    }
    let absent = optional().filter(|f| !cpu.has(*f)).map(Feature::name);
    if absent.clone().next().is_some() {
        let _ = writeln!(c, "Absent       {}", List(absent));
    }
    let _ = writeln!(c, "Clock        {}", clock.summary());
    if let Some(choice) = clock.choice {
        let hz = choice.rate.hz();
        let _ = writeln!(
            c,
            "TSC rate     {hz} Hz   about {} ps per count",
            1_000_000_000_000u64.div_ceil(hz)
        );
    }
    if let Some((name, interval)) = clock.measured {
        let _ = writeln!(
            c,
            "Sampling     {name} midpoint +/- {} ppm",
            interval.uncertainty_ppm()
        );
    }
    for note in clock.notes() {
        c.styled(Ink::Dim, format_args!("{note}\n"));
    }
}

/// Instruction-set extensions, for comparison with other systems.
fn instructions(c: &mut Console) {
    let leaf = |n: u32| __cpuid_count(n, 0);
    let max = leaf(0).eax;
    if max < 1 {
        return;
    }
    let f = leaf(1);
    let extra = if max >= 7 { leaf(7).ebx } else { 0 };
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
