//! ACPI 6.6 sections 5.2.5 through 5.2.12. Decode packed, little-endian
//! firmware bytes without assuming alignment or casting to Rust structs.
pub trait Tables {
    /// Return exactly len bytes only if the entire physical span is mapped
    /// firmware table space. No discovery routine may read arbitrary RAM.
    fn read(&self, address: u64, len: usize) -> Option<&[u8]>;
}
type Result<T> = core::result::Result<T, &'static str>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Route {
    pub gsi: u32,
    pub low: bool,
    pub level: bool,
}
impl Route {
    pub fn entry(self, vector: u8) -> u32 {
        u32::from(vector) | (u32::from(self.low) << 13) | (u32::from(self.level) << 15)
    }
}

/// FADT RESET_REG in system I/O space with its RESET_VALUE. See ACPI 6.6
/// section 4.8.3.6 and section 5.2.9, Tables 5.9 and 5.10.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResetRegister {
    pub port: u16,
    pub value: u8,
}

/// One PM1 control register in system I/O space, its status register
/// (the first half of the matching event block) and the S5 sleep type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pm1 {
    pub control: u16,
    pub status: Option<u16>,
    pub sleep_type: u8,
}

/// SMI_CMD port with the ACPI_ENABLE and ACPI_DISABLE values. ACPI 6.6
/// sections 16.3.1 and 16.3.4 switch between legacy and ACPI mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcpiMode {
    pub port: u16,
    pub enable: u8,
    pub disable: u8,
}

/// Why ACPI soft off is unavailable. A rejected AML term also gives its
/// byte offset in the DSDT, to compare with a disassembly of the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unavailable {
    pub reason: &'static str,
    pub dsdt_offset: Option<usize>,
}
impl From<&'static str> for Unavailable {
    fn from(reason: &'static str) -> Self {
        Self {
            reason,
            dsdt_offset: None,
        }
    }
}
impl core::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        f.write_str(self.reason)?;
        match self.dsdt_offset {
            Some(offset) => write!(f, " at DSDT offset {offset:#x}"),
            None => Ok(()),
        }
    }
}

/// ACPI soft off (S5) through the PM1 control registers. See ACPI 6.6
/// section 4.8.3.2 for PM1 control and section 16.1.7 for the sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SoftOff {
    pub a: Pm1,
    pub b: Option<Pm1>,
    pub mode: Option<AcpiMode>,
}

/// CMOS clock details from the FADT. ACPI 6.6 section 4.8.2.4 describes
/// CENTURY as a CMOS RAM index. Bit 5 of the IA-PC boot flags (section
/// 5.2.9.3, Table 5.11) says the CMOS RTC is absent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clock {
    pub present: bool,
    pub century: Option<u8>,
}
impl Default for Clock {
    /// Without firmware data, assume a PC clock without a century register.
    fn default() -> Self {
        Self {
            present: true,
            century: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct IoApic {
    pub id: u8,
    pub address: u32,
    pub first: u32,
}
#[derive(Debug)]
pub struct Platform {
    pub xsdt: bool,
    pub processors: usize,
    pub lapic: u64,
    pub legacy_pic: bool,
    pub i8042: Option<bool>,
    pub timer: Route,
    pub keyboard: Route,
    /// A missing or unusable register never fails discovery.
    pub reset: core::result::Result<ResetRegister, &'static str>,
    /// Likewise, unsupported power-off data never fails discovery.
    pub soft_off: core::result::Result<SoftOff, Unavailable>,
    pub clock: Clock,
    /// The HPET's register block. A missing or unusable table never fails
    /// discovery.
    pub hpet: core::result::Result<u64, &'static str>,
    controllers: [IoApic; 8],
    used: usize,
}
impl Platform {
    pub fn controllers(&self) -> &[IoApic] {
        &self.controllers[..self.used]
    }
}

fn checksum(bytes: &[u8]) -> Result<()> {
    if bytes.iter().fold(0u8, |sum, b| sum.wrapping_add(*b)) == 0 {
        Ok(())
    } else {
        Err("ACPI checksum mismatch")
    }
}
// Callers validate the structure size before reading any fixed fields.
fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}
fn le64(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}
fn read(t: &impl Tables, addr: u64, len: usize) -> Result<&[u8]> {
    if addr == 0 || addr.checked_add(len as u64).is_none() {
        return Err("invalid ACPI address");
    }
    t.read(addr, len)
        .filter(|b| b.len() == len)
        .ok_or("ACPI range outside firmware tables")
}
// The register may be in I/O, memory or bus 0 PCI configuration space.
// Like ACPICA acpi_reset() in Linux v6.18, write 8 bits to an I/O port and
// ignore the bit width and offset fields, which some firmware fills
// incorrectly. Memory and PCI registers are not supported yet.
fn reset_register(fadt: &[u8]) -> Result<ResetRegister> {
    if fadt[8] < 2 || fadt.len() < 129 {
        return Err("FADT has no reset register");
    }
    if le32(fadt, 112) & (1 << 10) == 0 {
        return Err("FADT reset flag clear");
    }
    match fadt[116] {
        1 => u16::try_from(le64(fadt, 120))
            .ok()
            .filter(|&port| port != 0)
            .map(|port| ResetRegister {
                port,
                value: fadt[128],
            })
            .ok_or("invalid reset port"),
        0 => Err("reset register in memory space"),
        2 => Err("reset register in PCI space"),
        _ => Err("reset register in unknown space"),
    }
}

// Prefer a nonzero 64-bit GAS from FADT revision 3 or later, as ACPICA
// acpi_tb_select_address() does by default. Otherwise use the 32-bit
// block. Section 5.2.9 Table 5.9 gives both offsets for each block.
fn io_block(fadt: &[u8], legacy: usize, extended: usize, len: u8) -> Result<Option<u16>> {
    let gas = fadt.get(extended..extended + 12).filter(|_| fadt[8] >= 3);
    let address = match gas {
        Some(g) if le64(g, 4) != 0 => {
            if g[0] != 1 {
                return Err("PM1 register outside I/O space");
            }
            // We perform word transfers at offset zero. A zero bit width
            // or access size leaves it unspecified in several PC tables.
            if g[2] != 0 || (g[1] != 0 && g[1] < 16) || g[3] > 2 {
                return Err("unsupported PM1 register layout");
            }
            le64(g, 4)
        }
        _ => u64::from(le32(fadt, legacy)),
    };
    match address {
        0 => Ok(None),
        port if port <= 0x1_0000 - u64::from(len.max(2)) => Ok(Some(port as u16)),
        _ => Err("invalid PM1 port"),
    }
}

// Signature, length and checksum must all hold. The scan only sees the
// definition block after the header.
const DSDT_HEADER: usize = 36;
fn definition_block<'a>(t: &'a impl Tables, fadt: &[u8]) -> Result<&'a [u8]> {
    let extended = fadt
        .get(140..148)
        .filter(|_| fadt[8] >= 3)
        .map_or(0, |x| le64(x, 0));
    let address = if extended != 0 {
        extended
    } else {
        u64::from(le32(fadt, 40))
    };
    match table(t, address) {
        Ok(dsdt) if &dsdt[..4] == b"DSDT" => Ok(&dsdt[DSDT_HEADER..]),
        _ => Err("invalid DSDT"),
    }
}

// Hardware-reduced platforms use SLEEP_CONTROL_REG instead, which is not
// supported yet. PM1 control is 16 bits and the event block holds 16-bit
// status and enable halves.
fn soft_off(t: &impl Tables, fadt: &[u8]) -> core::result::Result<SoftOff, Unavailable> {
    if fadt.len() < 116 {
        return Err("short FADT".into());
    }
    if le32(fadt, 112) & (1 << 20) != 0 {
        return Err("hardware-reduced ACPI".into());
    }
    if fadt[89] < 2 {
        return Err("invalid PM1 control length".into());
    }
    let (events, controls) = (fadt[88], fadt[89]);
    let control_a = io_block(fadt, 64, 172, controls)?.ok_or("no PM1a control block")?;
    let control_b = io_block(fadt, 68, 184, controls)?;
    let status_a = io_block(fadt, 56, 148, events)?;
    let status_b = io_block(fadt, 60, 160, events)?;
    if (status_a.is_some() || status_b.is_some()) && (events < 4 || !events.is_multiple_of(2)) {
        return Err("invalid PM1 event length".into());
    }
    let (type_a, type_b) =
        crate::aml::soft_off_types(definition_block(t, fadt)?).map_err(|e| Unavailable {
            reason: e.reason,
            dsdt_offset: Some(DSDT_HEADER + e.offset),
        })?;
    let mode = match (le32(fadt, 48), fadt[52]) {
        (0, _) | (_, 0) => None,
        (port, enable) => Some(AcpiMode {
            port: u16::try_from(port).or(Err("invalid SMI command port"))?,
            enable,
            disable: fadt[53],
        }),
    };
    // A status clear must never hit a control or mode register. Compare
    // full block extents, including the enable half of each event block.
    let blocks = [
        (Some(control_a), controls),
        (control_b, controls),
        (status_a, events),
        (status_b, events),
        (mode.map(|m| m.port), 1),
    ];
    for (i, &(start, len)) in blocks.iter().enumerate() {
        let Some(start) = start.map(u32::from) else {
            continue;
        };
        for &(other, size) in &blocks[..i] {
            if let Some(other) = other.map(u32::from)
                && start < other + u32::from(size)
                && other < start + u32::from(len)
            {
                return Err("overlapping ACPI power registers".into());
            }
        }
    }
    Ok(SoftOff {
        a: Pm1 {
            control: control_a,
            status: status_a,
            sleep_type: type_a,
        },
        b: control_b.map(|control| Pm1 {
            control,
            status: status_b,
            sleep_type: type_b,
        }),
        mode,
    })
}

// Registers 0 to 13 hold the clock itself, so a century index must lie
// in the rest of bank 0. Zero means the firmware has no century register.
fn clock(fadt: &[u8]) -> Clock {
    let flags = fadt.get(109).filter(|_| fadt[8] >= 3).copied().unwrap_or(0);
    Clock {
        present: flags & (1 << 5) == 0,
        century: fadt.get(108).copied().filter(|i| (14..128).contains(i)),
    }
}

/// IA-PC HPET specification 1.0a, section 3.2.4, Table 3: the register
/// block's address is a Generic Address Structure at offset 40. The
/// registers fill 1 KiB and must be 1 KiB aligned (section 2.3).
fn hpet(table: &[u8]) -> Result<u64> {
    if table.len() < 56 {
        return Err("short HPET table");
    }
    if table[40] != 0 {
        return Err("HPET outside memory space");
    }
    let address = le64(table, 44);
    if address == 0 || !address.is_multiple_of(1024) {
        return Err("invalid HPET address");
    }
    Ok(address)
}

fn root(t: &impl Tables, addr: u64) -> Result<(u64, bool)> {
    let r = read(t, addr, 20)?;
    if &r[..8] != b"RSD PTR " {
        return Err("invalid RSDP signature");
    }
    checksum(r)?;
    if r[15] >= 2 {
        let len = le32(read(t, addr, 36)?, 20) as usize;
        if !(36..=4096).contains(&len) {
            return Err("invalid RSDP length");
        }
        let full = read(t, addr, len)?;
        checksum(full)?;
        let xsdt = le64(full, 24);
        if xsdt != 0 {
            return Ok((xsdt, true));
        }
    }
    Ok((le32(r, 16).into(), false))
}
fn table(t: &impl Tables, addr: u64) -> Result<&[u8]> {
    let len = le32(read(t, addr, 36)?, 4) as usize;
    if !(36..=1024 * 1024).contains(&len) {
        return Err("invalid ACPI table length");
    }
    let data = read(t, addr, len)?;
    checksum(data)?;
    Ok(data)
}

pub fn discover(t: &impl Tables, rsdp: u64) -> Result<Platform> {
    let (addr, xsdt) = root(t, rsdp)?;
    let root = table(t, addr)?;
    let width = if xsdt { 8 } else { 4 };
    let signature = if xsdt { b"XSDT" } else { b"RSDT" };
    if &root[..4] != signature
        || !(root.len() - 36).is_multiple_of(width)
        || (root.len() - 36) / width > 4096
    {
        return Err("invalid ACPI root directory");
    }
    let mut madt = None;
    let mut i8042 = None;
    let mut reset = Err("FADT not present");
    let mut power = Err("FADT not present".into());
    let mut rtc = Clock::default();
    let mut timer = None;
    for entry in root[36..].chunks_exact(width) {
        let at = if xsdt {
            le64(entry, 0)
        } else {
            u64::from(le32(entry, 0))
        };
        if at == 0 {
            continue;
        }
        match read(t, at, 4)? {
            b"APIC" => {
                if madt.is_some() {
                    return Err("duplicate MADT");
                }
                madt = Some(table(t, at)?);
            }
            b"FACP" => {
                let fadt = table(t, at)?;
                if fadt[8] >= 3 && fadt.len() >= 111 {
                    i8042 = Some(fadt[109] & 2 != 0);
                }
                reset = reset_register(fadt);
                power = soft_off(t, fadt);
                rtc = clock(fadt);
            }
            // Linux also uses the first HPET table it finds.
            b"HPET" if timer.is_none() => {
                timer = Some(table(t, at).and_then(hpet));
            }
            _ => {}
        }
    }
    let m = madt.ok_or("MADT not present")?;
    if m.len() < 44 {
        return Err("short MADT");
    }
    let mut platform = Platform {
        xsdt,
        processors: 0,
        lapic: le32(m, 36).into(),
        legacy_pic: le32(m, 40) & 1 != 0,
        i8042,
        reset,
        soft_off: power,
        clock: rtc,
        hpet: timer.unwrap_or(Err("no HPET table")),
        timer: Route::default(),
        keyboard: Route {
            gsi: 1,
            ..Default::default()
        },
        controllers: [IoApic::default(); 8],
        used: 0,
    };
    let mut left = &m[44..];
    let mut overrides = [false; 2];
    let mut address_override = false;
    while !left.is_empty() {
        let len = *left.get(1).ok_or("truncated MADT record")? as usize;
        let min = match left[0] {
            0 => 8,
            1 => 12,
            2 => 10,
            5 => 12,
            9 => 16,
            _ => 2,
        };
        if len < min || len > left.len() {
            return Err("invalid MADT record length");
        }
        let (r, rest) = left.split_at(len);
        left = rest;
        match r[0] {
            0 | 9 => {
                let flags = le32(r, if r[0] == 0 { 4 } else { 8 });
                if flags & 1 != 0 {
                    platform.processors += 1;
                }
            }
            1 => {
                let io = IoApic {
                    id: r[2],
                    address: le32(r, 4),
                    first: le32(r, 8),
                };
                if io.address == 0 || !io.address.is_multiple_of(4096) {
                    return Err("invalid I/O APIC address");
                }
                if platform
                    .controllers()
                    .iter()
                    .any(|x| x.first == io.first || x.address == io.address)
                {
                    return Err("duplicate I/O APIC");
                }
                *platform
                    .controllers
                    .get_mut(platform.used)
                    .ok_or("too many I/O APICs")? = io;
                platform.used += 1;
            }
            2 if r[2] == 0 && r[3] < 2 => {
                let irq = r[3] as usize;
                if overrides[irq] {
                    return Err("duplicate ISA override");
                }
                overrides[irq] = true;
                let flags = u16::from_le_bytes([r[8], r[9]]);
                if flags & !15 != 0 || flags & 3 == 2 || flags & 12 == 8 {
                    return Err("invalid ISA interrupt flags");
                }
                let route = Route {
                    gsi: le32(r, 4),
                    low: flags & 3 == 3,
                    level: flags & 12 == 12,
                };
                if irq == 0 {
                    platform.timer = route;
                } else {
                    platform.keyboard = route;
                }
            }
            5 => {
                if address_override {
                    return Err("duplicate local APIC override");
                }
                address_override = true;
                platform.lapic = le64(r, 4);
            }
            _ => {}
        }
    }
    if platform.lapic == 0 || !platform.lapic.is_multiple_of(4096) {
        return Err("invalid local APIC address");
    }
    if platform.timer.gsi == platform.keyboard.gsi {
        return Err("conflicting timer and keyboard routes");
    }
    Ok(platform)
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Image([u8; 1024]);
    impl Tables for Image {
        fn read(&self, a: u64, len: usize) -> Option<&[u8]> {
            let start = a as usize;
            self.0.get(start..start.checked_add(len)?)
        }
    }
    fn seal(bytes: &mut [u8], at: usize) {
        bytes[at] = 0;
        bytes[at] = bytes.iter().fold(0u8, |a, b| a.wrapping_sub(*b));
    }
    fn write_table(dest: &mut [u8], sig: &[u8; 4], len: usize) {
        dest[..4].copy_from_slice(sig);
        dest[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        dest[8] = 4;
        seal(&mut dest[..len], 9);
    }
    // Deliberately misaligned root and directory. Only enabled CPUs count.
    fn fixture(xsdt: bool) -> Image {
        let mut image = Image([0; 1024]);
        let d = &mut image.0;
        d[1..9].copy_from_slice(b"RSD PTR ");
        if xsdt {
            d[16] = 2;
            d[21] = 36;
            d[25] = 65;
            d[101..109].copy_from_slice(&256u64.to_le_bytes());
            d[109..117].copy_from_slice(&512u64.to_le_bytes());
            write_table(&mut d[65..], b"XSDT", 52);
        } else {
            d[17] = 65;
            d[101..105].copy_from_slice(&256u32.to_le_bytes());
            d[105..109].copy_from_slice(&512u32.to_le_bytes());
            write_table(&mut d[65..], b"RSDT", 44);
        }
        seal(&mut d[1..21], 8);
        seal(&mut d[1..37], 32);
        d[512 + 109] = 2;
        write_table(&mut d[512..], b"FACP", 116);
        let m = &mut d[256..];
        m[36..40].copy_from_slice(&0xfee00000u32.to_le_bytes());
        m[40] = 1;
        m[44..52].copy_from_slice(&[0, 8, 0, 0, 1, 0, 0, 0]);
        m[52..60].copy_from_slice(&[0, 8, 1, 1, 0, 0, 0, 0]);
        m[60..72].copy_from_slice(&[1, 12, 2, 0, 0, 0, 192, 254, 0, 0, 0, 0]);
        m[72..82].copy_from_slice(&[2, 10, 0, 0, 2, 0, 0, 0, 0, 0]);
        m[82..92].copy_from_slice(&[2, 10, 0, 1, 5, 0, 0, 0, 15, 0]);
        m[92..94].copy_from_slice(&[127, 2]);
        m[94..110].copy_from_slice(&[9, 16, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0]);
        write_table(m, b"APIC", 110);
        image
    }
    /// Add a table at `at` to the fixture's root directory.
    fn add_table(image: &mut Image, xsdt: bool, at: usize) {
        let d = &mut image.0;
        let width = if xsdt { 8 } else { 4 };
        let len = u32::from_le_bytes(d[69..73].try_into().unwrap()) as usize;
        let entry = &mut d[65 + len..65 + len + width];
        entry.copy_from_slice(&(at as u64).to_le_bytes()[..width]);
        let root = if xsdt { b"XSDT" } else { b"RSDT" };
        write_table(&mut d[65..], root, len + width);
    }
    fn with_hpet(xsdt: bool, edit: impl FnOnce(&mut [u8])) -> Image {
        let mut image = fixture(xsdt);
        let h = &mut image.0[400..456];
        h[40] = 0;
        h[41] = 64;
        h[44..52].copy_from_slice(&0xfed0_0000u64.to_le_bytes());
        write_table(h, b"HPET", 56);
        edit(h);
        add_table(&mut image, xsdt, 400);
        image
    }
    #[test]
    fn hpet_address_is_optional_and_validated() {
        for x in [false, true] {
            assert_eq!(discover(&fixture(x), 1).unwrap().hpet, Err("no HPET table"));
            let found = |edit: fn(&mut [u8])| discover(&with_hpet(x, edit), 1).unwrap().hpet;
            assert_eq!(found(|_| {}), Ok(0xfed0_0000));
            assert_eq!(
                found(|h| {
                    h[40] = 1;
                    seal(&mut h[..56], 9)
                }),
                Err("HPET outside memory space")
            );
            assert_eq!(
                found(|h| {
                    h[44] = 0x10;
                    seal(&mut h[..56], 9)
                }),
                Err("invalid HPET address")
            );
            assert_eq!(
                found(|h| {
                    h[44..52].fill(0);
                    seal(&mut h[..56], 9)
                }),
                Err("invalid HPET address")
            );
            assert_eq!(
                found(|h| write_table(h, b"HPET", 52)),
                Err("short HPET table")
            );
            // A damaged HPET table leaves the rest of discovery intact.
            assert_eq!(found(|h| h[50] ^= 1), Err("ACPI checksum mismatch"));
        }
    }
    #[test]
    fn both_roots_and_overrides() {
        for x in [false, true] {
            let p = discover(&fixture(x), 1).unwrap();
            assert_eq!(
                (p.xsdt, p.processors, p.i8042, p.legacy_pic),
                (x, 2, Some(true), true)
            );
            assert_eq!(p.controllers()[0].address, 0xfec00000);
            assert_eq!(p.timer.gsi, 2);
            assert_eq!(
                p.keyboard,
                Route {
                    gsi: 5,
                    low: true,
                    level: true
                }
            );
            assert_eq!(p.keyboard.entry(33), 0xa021);
        }
    }
    #[test]
    fn latitude_flag_clear_preserves_keyboard_route() {
        let mut d = fixture(true);
        d.0[512 + 109] &= !2;
        seal(&mut d.0[512..628], 9);
        // Leave IRQ0 overridden to GSI 2, use the default IRQ1 route.
        write_table(&mut d.0[256..], b"APIC", 82);
        let p = discover(&d, 1).unwrap();
        assert_eq!(
            (p.i8042, p.legacy_pic, p.timer.gsi, p.keyboard.gsi),
            (Some(false), true, 2, 1)
        );
    }
    #[test]
    fn reject_checksum_and_out_of_range() {
        for at in [10, 33, 70, 266, 526] {
            let mut d = fixture(true);
            d.0[at] ^= 1;
            assert!(discover(&d, 1).is_err());
        }
        let d = fixture(true);
        for at in [0, 1000, u64::MAX] {
            assert!(discover(&d, at).is_err());
        }
    }
    #[test]
    fn reject_bad_records_even_with_valid_checksum() {
        for (at, value) in [
            (45, 0),
            (45, 1),
            (61, 11),
            (73, 250),
            (90, 2),
            (85, 0),
            (86, 2),
        ] {
            let mut d = fixture(true);
            d.0[256 + at] = value;
            seal(&mut d.0[256..366], 9);
            assert!(discover(&d, 1).is_err());
        }
    }
    // Rewrite the fixture FADT with a reset register and reseal it.
    fn reset_fixture(revision: u8, len: usize, flags: u32, space: u8, address: u64) -> Image {
        let mut d = fixture(true);
        let f = &mut d.0[512..];
        f[112..116].copy_from_slice(&flags.to_le_bytes());
        // Linux and ACPICA ignore a wrong width or offset, and so do we.
        f[116..120].copy_from_slice(&[space, 0, 3, 1]);
        f[120..128].copy_from_slice(&address.to_le_bytes());
        f[128] = 0x0f;
        write_table(f, b"FACP", len);
        f[8] = revision;
        seal(&mut f[..len], 9);
        d
    }
    #[test]
    fn reset_register_in_io_space() {
        for (revision, len) in [(2, 129), (6, 276)] {
            let p = discover(&reset_fixture(revision, len, 1 << 10, 1, 0xcf9), 1).unwrap();
            assert_eq!(
                p.reset,
                Ok(ResetRegister {
                    port: 0xcf9,
                    value: 0x0f
                })
            );
            assert_eq!(p.i8042, (revision >= 3).then_some(true));
        }
        let p = discover(&fixture(true), 1).unwrap();
        assert_eq!(p.reset, Err("FADT has no reset register"));
    }
    #[test]
    fn unusable_reset_register_keeps_discovery() {
        for (fixture, reason) in [
            (
                reset_fixture(1, 129, 1 << 10, 1, 0xcf9),
                "FADT has no reset register",
            ),
            (
                reset_fixture(6, 128, 1 << 10, 1, 0xcf9),
                "FADT has no reset register",
            ),
            (
                reset_fixture(6, 276, !(1 << 10), 1, 0xcf9),
                "FADT reset flag clear",
            ),
            (reset_fixture(6, 276, 1 << 10, 1, 0), "invalid reset port"),
            (
                reset_fixture(6, 276, 1 << 10, 1, 0x1_0000),
                "invalid reset port",
            ),
            (
                reset_fixture(6, 276, 1 << 10, 0, 0xfee0_0000),
                "reset register in memory space",
            ),
            (
                reset_fixture(6, 276, 1 << 10, 2, 0xcf9),
                "reset register in PCI space",
            ),
            (
                reset_fixture(6, 276, 1 << 10, 0x7f, 0xcf9),
                "reset register in unknown space",
            ),
        ] {
            let p = discover(&fixture, 1).unwrap();
            assert_eq!(p.reset, Err(reason));
            assert_eq!((p.timer.gsi, p.keyboard.gsi), (2, 5));
        }
    }
    // QEMU's \_S5 definition. ACPI 6.6 Table 7.11 lists SLP_TYPa first.
    const S5: [u8; 12] = [8, b'_', b'S', b'5', b'_', 0x12, 6, 4, 0, 0, 0, 0];
    // FADT with i440fx-style 32-bit PM1 blocks and SMI_CMD, and a DSDT at
    // 800 containing `body`. `edit` changes the FADT before it is sealed.
    fn power_fixture(revision: u8, len: usize, body: &[u8], edit: impl FnOnce(&mut [u8])) -> Image {
        let mut d = fixture(true);
        d.0[836..836 + body.len()].copy_from_slice(body);
        write_table(&mut d.0[800..], b"DSDT", 36 + body.len());
        let f = &mut d.0[512..];
        f[40..44].copy_from_slice(&800u32.to_le_bytes());
        f[48..54].copy_from_slice(&[0xb2, 0, 0, 0, 0xf1, 0xf0]);
        f[56..60].copy_from_slice(&0x600u32.to_le_bytes());
        f[64..68].copy_from_slice(&0x604u32.to_le_bytes());
        f[88..90].copy_from_slice(&[4, 2]);
        edit(f);
        write_table(f, b"FACP", len);
        f[8] = revision;
        seal(&mut f[..len], 9);
        d
    }
    fn gas(f: &mut [u8], at: usize, space: u8, address: u64) {
        f[at..at + 4].copy_from_slice(&[space, 16, 0, 2]);
        f[at + 4..at + 12].copy_from_slice(&address.to_le_bytes());
    }
    #[test]
    fn soft_off_from_legacy_blocks() {
        let p = discover(&power_fixture(1, 116, &S5, |_| {}), 1).unwrap();
        let expected = SoftOff {
            a: Pm1 {
                control: 0x604,
                status: Some(0x600),
                sleep_type: 0,
            },
            b: None,
            mode: Some(AcpiMode {
                port: 0xb2,
                enable: 0xf1,
                disable: 0xf0,
            }),
        };
        assert_eq!(p.soft_off, Ok(expected));
        // Without SMI_CMD the firmware has no mode switch.
        let p = discover(&power_fixture(1, 116, &S5, |f| f[48] = 0), 1).unwrap();
        assert_eq!(p.soft_off.unwrap().mode, None);
    }
    #[test]
    fn soft_off_prefers_extended_blocks_and_finds_pm1b() {
        let body = [
            8, b'\\', b'_', b'S', b'5', b'_', 0x12, 8, 4, 0x0a, 7, 0x0a, 3, 0, 0,
        ];
        let p = discover(
            &power_fixture(3, 244, &body, |f| {
                // The 32-bit DSDT pointer is stale. X_DSDT wins.
                f[40..44].fill(0xee);
                f[140..148].copy_from_slice(&800u64.to_le_bytes());
                gas(f, 148, 1, 0x1800);
                gas(f, 172, 1, 0x1804);
                f[60..64].copy_from_slice(&0x1900u32.to_le_bytes());
                f[68..72].copy_from_slice(&0x1904u32.to_le_bytes());
            }),
            1,
        )
        .unwrap();
        let s = p.soft_off.unwrap();
        assert_eq!(
            (s.a, s.b),
            (
                Pm1 {
                    control: 0x1804,
                    status: Some(0x1800),
                    sleep_type: 7
                },
                Some(Pm1 {
                    control: 0x1904,
                    status: Some(0x1900),
                    sleep_type: 3
                })
            )
        );
    }
    #[test]
    fn reject_invalid_word_transfers_before_using_power_registers() {
        let check = |edit: fn(&mut [u8])| {
            let p = discover(&power_fixture(6, 244, &S5, edit), 1).unwrap();
            assert_eq!((p.timer.gsi, p.keyboard.gsi), (2, 5));
            p.soft_off.unwrap_err().reason
        };
        assert_eq!(check(|f| gas(f, 172, 1, 0xffff)), "invalid PM1 port");
        assert_eq!(check(|f| gas(f, 148, 1, 0xfffe)), "invalid PM1 port");
        assert_eq!(check(|f| f[88] = 3), "invalid PM1 event length");
        assert_eq!(
            check(|f| {
                gas(f, 172, 1, 0x604);
                f[174] = 1
            }),
            "unsupported PM1 register layout"
        );
        assert_eq!(
            check(|f| gas(f, 184, 1, 0x605)),
            "overlapping ACPI power registers"
        );
        assert_eq!(
            check(|f| gas(f, 172, 1, 0x603)),
            "overlapping ACPI power registers"
        );
    }
    #[test]
    fn unsupported_soft_off_keeps_discovery() {
        let no_s5 = [0xa3; 12];
        for (image, reason) in [
            (
                power_fixture(1, 116, &S5, |f| {
                    f[112..116].copy_from_slice(&(1u32 << 20).to_le_bytes())
                }),
                "hardware-reduced ACPI",
            ),
            (
                power_fixture(1, 116, &S5, |f| f[64..68].fill(0)),
                "no PM1a control block",
            ),
            (
                power_fixture(1, 116, &S5, |f| {
                    f[64..68].copy_from_slice(&0x1_0000u32.to_le_bytes())
                }),
                "invalid PM1 port",
            ),
            (
                power_fixture(3, 244, &S5, |f| gas(f, 172, 0, 0xfed0_0000)),
                "PM1 register outside I/O space",
            ),
            (
                power_fixture(1, 116, &S5, |f| f[89] = 1),
                "invalid PM1 control length",
            ),
            (
                power_fixture(1, 116, &S5, |f| f[40..44].fill(0)),
                "invalid DSDT",
            ),
            (
                power_fixture(1, 116, &S5, |f| {
                    f[40..44].copy_from_slice(&256u32.to_le_bytes())
                }),
                "invalid DSDT",
            ),
            (power_fixture(1, 116, &no_s5, |_| {}), "no \\_S5 package"),
            (
                power_fixture(1, 116, &S5, |f| {
                    f[48..52].copy_from_slice(&0x1_0000u32.to_le_bytes())
                }),
                "invalid SMI command port",
            ),
            (power_fixture(1, 100, &S5, |_| {}), "short FADT"),
        ] {
            let p = discover(&image, 1).unwrap();
            assert_eq!(p.soft_off.map_err(|e| e.reason), Err(reason));
            assert_eq!((p.timer.gsi, p.keyboard.gsi), (2, 5));
        }
        // A corrupted DSDT byte breaks its checksum.
        let mut d = power_fixture(1, 116, &S5, |_| {});
        d.0[840] ^= 1;
        assert_eq!(
            discover(&d, 1).unwrap().soft_off,
            Err(Unavailable::from("invalid DSDT"))
        );
        // A directory without a FADT.
        let mut d = fixture(true);
        d.0[109..117].fill(0);
        seal(&mut d.0[65..117], 9);
        let p = discover(&d, 1).unwrap();
        assert_eq!(
            (p.reset, p.soft_off.map(|_| ()).map_err(|e| e.reason)),
            (Err("FADT not present"), Err("FADT not present"))
        );
        assert_eq!(p.i8042, None);
    }
    #[test]
    fn cmos_clock_flags() {
        let clock_of = |revision, edit: fn(&mut [u8])| {
            discover(&power_fixture(revision, 116, &S5, edit), 1)
                .unwrap()
                .clock
        };
        let present = |century| Clock {
            present: true,
            century,
        };
        assert_eq!(clock_of(3, |f| f[108] = 0x32), present(Some(0x32)));
        assert_eq!(clock_of(3, |f| f[108] = 0), present(None));
        // Clock registers and bank 1 cannot hold the century.
        assert_eq!(clock_of(3, |f| f[108] = 9), present(None));
        assert_eq!(clock_of(3, |f| f[108] = 0x80), present(None));
        let absent = clock_of(3, |f| f[109] |= 1 << 5);
        assert!(!absent.present);
        // Revision 1 has no IA-PC boot flags.
        assert!(clock_of(1, |f| f[109] |= 1 << 5).present);
        let mut d = fixture(true);
        d.0[109..117].fill(0);
        seal(&mut d.0[65..117], 9);
        assert_eq!(discover(&d, 1).unwrap().clock, Clock::default());
    }
    #[test]
    fn default_routes_without_overrides() {
        let mut d = fixture(true);
        write_table(&mut d.0[256..], b"APIC", 72);
        let p = discover(&d, 1).unwrap();
        assert_eq!((p.timer.gsi, p.keyboard.gsi), (0, 1));
        assert_eq!(p.keyboard.entry(33), 33);
    }
}
