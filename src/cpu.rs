//! Processor identification from CPUID and the control registers. Intel
//! SDM vol. 2A, CPUID (Tables 3-8 and 3-11 to 3-20), and vol. 3A sections
//! 2.5 (CR0, CR4) and 2.2.1 (IA32_EFER). AMD's APM vol. 3, appendix E,
//! defines every bit used here the same way. Decoding is separate from the
//! instruction so the host tests can replay any processor.

/// The CPUID instruction, or a recording of it.
pub trait Cpuid {
    /// EAX, EBX, ECX and EDX for a leaf and subleaf.
    fn query(&self, leaf: u32, subleaf: u32) -> [u32; 4];
}

const EBX: usize = 1;
const ECX: usize = 2;
const EDX: usize = 3;
const EXTENDED: u32 = 0x8000_0000;
const HYPERVISOR: u32 = 0x4000_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vendor {
    Intel,
    Amd,
    Other,
}

/// Capabilities RealOS checks or reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feature {
    LongMode,
    Nx,
    Tsc,
    Apic,
    InvariantTsc,
    TscDeadline,
    X2apic,
    Pcid,
    Invpcid,
    Smep,
    Smap,
    Fsgsbase,
    Xsave,
    Gigapages,
}

/// The kernel cannot run without these. Paging sets NX bits, and the
/// clock and the boot checks read the TSC.
pub const REQUIRED: [Feature; 3] = [Feature::LongMode, Feature::Nx, Feature::Tsc];

impl Feature {
    pub const ALL: [Feature; 14] = [
        Feature::LongMode,
        Feature::Nx,
        Feature::Tsc,
        Feature::Apic,
        Feature::InvariantTsc,
        Feature::TscDeadline,
        Feature::X2apic,
        Feature::Pcid,
        Feature::Invpcid,
        Feature::Smep,
        Feature::Smap,
        Feature::Fsgsbase,
        Feature::Xsave,
        Feature::Gigapages,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Feature::LongMode => "long mode",
            Feature::Nx => "NX",
            Feature::Tsc => "TSC",
            Feature::Apic => "local APIC",
            Feature::InvariantTsc => "invariant TSC",
            Feature::TscDeadline => "TSC deadline",
            Feature::X2apic => "x2APIC",
            Feature::Pcid => "PCID",
            Feature::Invpcid => "INVPCID",
            Feature::Smep => "SMEP",
            Feature::Smap => "SMAP",
            Feature::Fsgsbase => "FSGSBASE",
            Feature::Xsave => "XSAVE",
            Feature::Gigapages => "1 GiB pages",
        }
    }

    /// Leaf, register and bit. Leaf 7 is read with subleaf 0.
    fn location(self) -> (u32, usize, u32) {
        match self {
            Feature::Tsc => (1, EDX, 4),
            Feature::Apic => (1, EDX, 9),
            Feature::Pcid => (1, ECX, 17),
            Feature::X2apic => (1, ECX, 21),
            Feature::TscDeadline => (1, ECX, 24),
            Feature::Xsave => (1, ECX, 26),
            Feature::Fsgsbase => (7, EBX, 0),
            Feature::Smep => (7, EBX, 7),
            Feature::Invpcid => (7, EBX, 10),
            Feature::Smap => (7, EBX, 20),
            Feature::Nx => (0x8000_0001, EDX, 20),
            Feature::Gigapages => (0x8000_0001, EDX, 26),
            Feature::LongMode => (0x8000_0001, EDX, 29),
            Feature::InvariantTsc => (0x8000_0007, EDX, 8),
        }
    }

    fn bit(self) -> u32 {
        1 << Feature::ALL.iter().position(|&f| f == self).unwrap_or(0)
    }
}

/// A TSC rate the processor reports about itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Nominal {
    pub hz: u64,
    /// Derived from the base frequency in leaf 16h, not the crystal.
    pub estimate: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Processor {
    pub vendor: Vendor,
    id: [u8; 12],
    brand: Option<[u8; 48]>,
    hypervisor: Option<[u8; 12]>,
    max_leaf: u32,
    flags: u32,
    // Leaf 15h EAX, EBX and ECX, and leaf 16h EAX.
    ratio: [u32; 3],
    base_mhz: u32,
}

fn words(regs: [u32; 3]) -> [u8; 12] {
    let mut out = [0; 12];
    for (chunk, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(regs) {
        *chunk = word.to_le_bytes();
    }
    out
}

/// Printable ASCII without surrounding spaces or NULs. Intel pads some
/// brand strings on the left.
fn text(bytes: &[u8]) -> Option<&str> {
    let s = core::str::from_utf8(bytes).ok()?;
    let s = s.trim_matches([' ', '\0']);
    (!s.is_empty() && s.bytes().all(|b| (0x20..0x7f).contains(&b))).then_some(s)
}

impl Processor {
    pub fn read(c: &impl Cpuid) -> Self {
        let base = c.query(0, 0);
        let max_leaf = base[0];
        let id = words([base[EBX], base[EDX], base[ECX]]);
        let vendor = match &id {
            b"GenuineIntel" => Vendor::Intel,
            b"AuthenticAMD" => Vendor::Amd,
            _ => Vendor::Other,
        };
        // Leaves past the maximum return another leaf's data on Intel.
        let top = c.query(EXTENDED, 0)[0];
        let max_extended = if top >= EXTENDED { top } else { 0 };
        let get = |leaf: u32| {
            let limit = if leaf >= EXTENDED {
                max_extended
            } else {
                max_leaf
            };
            (leaf <= limit).then(|| c.query(leaf, 0))
        };
        let mut flags = 0;
        for f in Feature::ALL {
            let (leaf, reg, bit) = f.location();
            if get(leaf).is_some_and(|r| r[reg] & (1 << bit) != 0) {
                flags |= f.bit();
            }
        }
        let brand = (max_extended >= 0x8000_0004).then(|| {
            let mut out = [0; 48];
            for (i, chunk) in out.as_chunks_mut::<16>().0.iter_mut().enumerate() {
                let r = c.query(0x8000_0002 + i as u32, 0);
                for (dst, word) in chunk.as_chunks_mut::<4>().0.iter_mut().zip(r) {
                    *dst = word.to_le_bytes();
                }
            }
            out
        });
        // Leaf 1 ECX bit 31 is reserved for hypervisors to set.
        let hypervisor = get(1).filter(|r| r[ECX] & (1 << 31) != 0).map(|_| {
            let r = c.query(HYPERVISOR, 0);
            words([r[EBX], r[ECX], r[EDX]])
        });
        let ratio = get(0x15).map_or([0; 3], |r| [r[0], r[EBX], r[ECX]]);
        let base_mhz = get(0x16).map_or(0, |r| r[0] & 0xffff);
        Self {
            vendor,
            id,
            brand,
            hypervisor,
            max_leaf,
            flags,
            ratio,
            base_mhz,
        }
    }

    pub fn has(&self, f: Feature) -> bool {
        self.flags & f.bit() != 0
    }

    /// Required features the processor lacks.
    pub fn missing(&self) -> impl Iterator<Item = Feature> + '_ {
        REQUIRED.into_iter().filter(|&f| !self.has(f))
    }

    pub fn vendor_id(&self) -> &str {
        text(&self.id).unwrap_or("unknown")
    }

    pub fn brand(&self) -> Option<&str> {
        self.brand.as_ref().and_then(|b| text(b))
    }

    /// The hypervisor's vendor signature, if the processor reports one.
    pub fn hypervisor(&self) -> Option<&str> {
        self.hypervisor
            .as_ref()
            .map(|h| text(h).unwrap_or("unnamed"))
    }

    /// The TSC rate from leaf 15h: crystal × EBX / EAX. When the crystal
    /// field is zero, Linux v6.18 native_calibrate_tsc falls back on
    /// Intel processors to the base frequency in leaf 16h, which gives the
    /// TSC rate up to rounding. Other vendors get no estimate.
    pub fn nominal_tsc(&self) -> Result<Nominal, &'static str> {
        if self.max_leaf < 0x15 {
            return Err("no CPUID leaf 15h");
        }
        let [denominator, numerator, crystal] = self.ratio.map(u64::from);
        if denominator == 0 || numerator == 0 {
            return Err("CPUID 15h gives no TSC ratio");
        }
        if crystal != 0 {
            return Ok(Nominal {
                hz: crystal * numerator / denominator,
                estimate: false,
            });
        }
        if self.vendor == Vendor::Intel && self.base_mhz != 0 {
            return Ok(Nominal {
                hz: u64::from(self.base_mhz) * 1_000_000,
                estimate: true,
            });
        }
        Err("CPUID 15h gives no crystal frequency")
    }
}

/// Control-register state: what is switched on, as opposed to what the
/// processor supports.
#[derive(Clone, Copy, Debug, Default)]
pub struct Control {
    pub cr0: u64,
    pub cr4: u64,
    pub efer: u64,
    /// IA32_APIC_BASE, readable only with a local APIC.
    pub apic_base: Option<u64>,
}

impl Control {
    pub fn write_protect(&self) -> bool {
        self.cr0 & (1 << 16) != 0
    }

    /// Whether a feature is switched on, or None if it has no switch.
    pub fn enabled(&self, f: Feature) -> Option<bool> {
        let cr4 = |bit: u32| Some(self.cr4 & (1 << bit) != 0);
        match f {
            Feature::LongMode => Some(self.efer & (1 << 10) != 0),
            Feature::Nx => Some(self.efer & (1 << 11) != 0),
            Feature::Fsgsbase => cr4(16),
            Feature::Pcid => cr4(17),
            Feature::Xsave => cr4(18),
            Feature::Smep => cr4(20),
            Feature::Smap => cr4(21),
            Feature::Apic => Some(self.apic_base.is_some_and(|b| b & (1 << 11) != 0)),
            Feature::X2apic => Some(self.apic_base.is_some_and(|b| b & (1 << 10) != 0)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{collections::BTreeMap, vec::Vec};

    /// A recorded processor. Unlisted leaves read as zero, and basic or
    /// extended leaves past their maximum return the last basic leaf, as
    /// Intel processors do. Hypervisor leaves are a separate range.
    struct Recording(BTreeMap<u32, [u32; 4]>);
    impl Cpuid for Recording {
        fn query(&self, leaf: u32, _: u32) -> [u32; 4] {
            let max = self.0.get(&0).map_or(0, |r| r[0]);
            let ext = self.0.get(&EXTENDED).map_or(0, |r| r[0]);
            let past = match leaf {
                EXTENDED.. => leaf > ext,
                HYPERVISOR.. => false,
                _ => leaf > max,
            };
            let leaf = if past { max } else { leaf };
            self.0.get(&leaf).copied().unwrap_or_default()
        }
    }

    fn id(name: &[u8; 12]) -> [u32; 3] {
        let w = |i: usize| u32::from_le_bytes(name[i..i + 4].try_into().unwrap());
        [w(0), w(8), w(4)]
    }

    fn intel(max: u32) -> Recording {
        let [b, c, d] = id(b"GenuineIntel");
        let mut m = BTreeMap::new();
        m.insert(0, [max, b, c, d]);
        m.insert(
            1,
            [
                0,
                0,
                (1 << 17) | (1 << 21) | (1 << 24) | (1 << 31),
                (1 << 4) | (1 << 9),
            ],
        );
        m.insert(7, [0, 1 | (1 << 7) | (1 << 10) | (1 << 20), 0, 0]);
        m.insert(EXTENDED, [0x8000_0008, 0, 0, 0]);
        m.insert(0x8000_0001, [0, 0, 0, (1 << 20) | (1 << 26) | (1 << 29)]);
        m.insert(0x8000_0007, [0, 0, 0, 1 << 8]);
        let brand = b"  11th Gen Intel(R) Core(TM) CPU @ 2.60GHz\0\0\0\0\0\0";
        for i in 0..3 {
            let words: Vec<u32> = brand[i * 16..i * 16 + 16]
                .as_chunks::<4>()
                .0
                .iter()
                .map(|w| u32::from_le_bytes(*w))
                .collect();
            m.insert(0x8000_0002 + i as u32, words.try_into().unwrap());
        }
        // The hypervisor signature runs EBX, ECX, EDX, unlike leaf 0.
        let [b, c, d] = id(b"TCGTCGTCGTCG");
        m.insert(HYPERVISOR, [0x4000_0001, b, d, c]);
        Recording(m)
    }

    #[test]
    fn decodes_features_identity_and_brand() {
        let p = Processor::read(&intel(0x16));
        assert_eq!(p.vendor, Vendor::Intel);
        assert_eq!(p.vendor_id(), "GenuineIntel");
        assert_eq!(p.brand(), Some("11th Gen Intel(R) Core(TM) CPU @ 2.60GHz"));
        assert_eq!(p.hypervisor(), Some("TCGTCGTCGTCG"));
        assert_eq!(p.missing().count(), 0);
        for f in Feature::ALL {
            assert!(p.has(f) != (f == Feature::Xsave), "{f:?}");
        }
    }

    #[test]
    fn each_feature_bit_is_independent() {
        for f in Feature::ALL {
            let mut r = intel(0x16);
            let (leaf, reg, bit) = f.location();
            r.0.get_mut(&leaf).unwrap()[reg] &= !(1 << bit);
            let p = Processor::read(&r);
            for g in Feature::ALL {
                assert_eq!(
                    p.has(g),
                    g != f && g != Feature::Xsave,
                    "{f:?} cleared, {g:?}"
                );
            }
            assert_eq!(p.missing().any(|m| m == f), REQUIRED.contains(&f));
        }
    }

    #[test]
    fn respects_the_maximum_leaves() {
        // Leaf 7 lies past the maximum, so Intel returns leaf 1's data,
        // whose bits must not be read as SMEP and friends.
        let mut r = intel(6);
        r.0.insert(6, [u32::MAX; 4]);
        let p = Processor::read(&r);
        for f in [
            Feature::Fsgsbase,
            Feature::Smep,
            Feature::Smap,
            Feature::Invpcid,
        ] {
            assert!(!p.has(f), "{f:?}");
        }
        assert_eq!(p.nominal_tsc(), Err("no CPUID leaf 15h"));

        // No extended leaves at all: no NX, no long mode, no brand.
        let mut r = intel(0x16);
        r.0.insert(EXTENDED, [0x1234, 0, 0, 0]);
        let p = Processor::read(&r);
        assert!(!p.has(Feature::Nx) && !p.has(Feature::LongMode));
        assert_eq!(p.brand(), None);
        let missing: Vec<_> = p.missing().collect();
        assert_eq!(missing, [Feature::LongMode, Feature::Nx]);
    }

    #[test]
    fn identifies_other_vendors_and_bare_metal() {
        let mut r = intel(0x16);
        let [b, c, d] = id(b"AuthenticAMD");
        r.0.insert(0, [0x10, b, c, d]);
        r.0.get_mut(&1).unwrap()[ECX] &= !(1 << 31);
        let p = Processor::read(&r);
        assert_eq!((p.vendor, p.hypervisor()), (Vendor::Amd, None));
        let [b, c, d] = id(b"HygonGenuine");
        r.0.insert(0, [0x10, b, c, d]);
        assert_eq!(Processor::read(&r).vendor, Vendor::Other);
        // Unprintable text is replaced rather than shown.
        r.0.insert(0, [0x10, 0x0102_0304, 0, 0]);
        r.0.insert(0x8000_0002, [0xffff_ffff; 4]);
        let p = Processor::read(&r);
        assert_eq!((p.vendor_id(), p.brand()), ("unknown", None));
    }

    #[test]
    fn nominal_tsc_from_leaves_15h_and_16h() {
        let with = |vendor: &[u8; 12], leaf15: [u32; 4], base: u32| {
            let mut r = intel(0x16);
            let [b, c, d] = id(vendor);
            r.0.insert(0, [0x16, b, c, d]);
            r.0.insert(0x15, leaf15);
            r.0.insert(0x16, [base, 0, 0, 0]);
            Processor::read(&r).nominal_tsc()
        };
        // 38.4 MHz crystal, ratio 114/2: 2188.8 MHz.
        assert_eq!(
            with(b"GenuineIntel", [2, 114, 38_400_000, 0], 2200),
            Ok(Nominal {
                hz: 2_188_800_000,
                estimate: false
            })
        );
        // Crystal not enumerated: Intel falls back to the 16h base MHz.
        // Only bits 15:0 hold the frequency.
        assert_eq!(
            with(b"GenuineIntel", [2, 216, 0, 0], 0xabcd_0000 | 2600),
            Ok(Nominal {
                hz: 2_600_000_000,
                estimate: true
            })
        );
        assert_eq!(
            with(b"AuthenticAMD", [2, 216, 0, 0], 2600),
            Err("CPUID 15h gives no crystal frequency")
        );
        assert_eq!(
            with(b"GenuineIntel", [2, 216, 0, 0], 0),
            Err("CPUID 15h gives no crystal frequency")
        );
        for ratio in [[0, 216, 24_000_000, 0], [2, 0, 24_000_000, 0]] {
            assert_eq!(
                with(b"GenuineIntel", ratio, 2600),
                Err("CPUID 15h gives no TSC ratio")
            );
        }
        // The largest values cannot overflow.
        let big = with(b"GenuineIntel", [1, u32::MAX, u32::MAX, 0], 0).unwrap();
        assert_eq!(big.hz, u64::from(u32::MAX) * u64::from(u32::MAX));
        // Without leaf 16h, no estimate.
        let mut r = intel(0x15);
        r.0.insert(0x15, [2, 216, 0, 0]);
        r.0.insert(0x16, [2600, 0, 0, 0]);
        assert_eq!(
            Processor::read(&r).nominal_tsc(),
            Err("CPUID 15h gives no crystal frequency")
        );
    }

    #[test]
    fn control_registers_show_what_is_switched_on() {
        let off = Control::default();
        assert!(!off.write_protect());
        let on = Control {
            cr0: 1 << 16,
            cr4: (1 << 16) | (1 << 17) | (1 << 18) | (1 << 20) | (1 << 21),
            efer: (1 << 10) | (1 << 11),
            apic_base: Some((1 << 11) | (1 << 10)),
        };
        assert!(on.write_protect());
        for f in Feature::ALL {
            let has_switch = !matches!(
                f,
                Feature::Tsc
                    | Feature::InvariantTsc
                    | Feature::TscDeadline
                    | Feature::Invpcid
                    | Feature::Gigapages
            );
            assert_eq!(on.enabled(f), has_switch.then_some(true), "{f:?}");
            assert_eq!(off.enabled(f), has_switch.then_some(false), "{f:?}");
        }
        // An xAPIC: enabled globally, not in x2APIC mode.
        let xapic = Control {
            apic_base: Some(0xfee0_0000 | (1 << 11)),
            ..off
        };
        assert_eq!(xapic.enabled(Feature::Apic), Some(true));
        assert_eq!(xapic.enabled(Feature::X2apic), Some(false));
    }
}
