//! A read-only reader for GUID Partition Tables. Section numbers refer to
//! the UEFI Specification 2.11, chapter 5, and appendix A for GUIDs.
//!
//! The reader reads through [`Sectors`], which has no way to write, and
//! never repairs a table. Section 5.3.2 asks software to restore a damaged
//! copy from the good one. RealOS only reports the damage. A damaged or
//! hostile table gives an error and never a panic, and every read stays on
//! the drive.
//!
//! A table is accepted when LBA 0 holds a protective MBR record (5.2.3) and
//! one copy passes 5.3.2's checks: signature, header CRC, MyLBA and the
//! entry array CRC. RealOS also requires the layout that 5.3.1 to 5.3.3
//! describe: a usable range on the drive, each entry array between its
//! header and the usable range, and used entries inside the usable range
//! without overlaps. The primary header is at LBA 1 and its AlternateLBA
//! names the backup. When the primary fails, the backup at the last LBA
//! is used instead.
use crate::store::{crc_step, crc_table};
use core::fmt::{self, Write};

type Result<T> = core::result::Result<T, &'static str>;

/// A drive addressed in logical blocks. It has no way to write.
pub trait Sectors {
    /// Bytes per logical block.
    fn sector_size(&self) -> usize;
    /// Logical blocks on the drive.
    fn sectors(&self) -> u64;
    /// Read whole logical blocks starting at `lba`.
    fn read(&mut self, lba: u64, buf: &mut [u8]) -> Result<()>;
}

/// A drive without a partition table.
pub const NONE: &str = "no partition table";
/// A drive with an MBR partition table but no protective GPT record.
pub const MBR: &str = "MBR partitions only, not GPT";
/// Most partitions listed. Tables usually have room for exactly 128.
pub const MAX_PARTITIONS: usize = 128;
// Bytes read at once: a whole number of sectors and of entries.
const CHUNK: usize = 4096;
// Largest entry array read: 8,192 of the usual 128-byte entries.
const MAX_ARRAY: u64 = 1 << 20;
const SIGNATURE: &[u8] = b"EFI PART";
const REVISION: u32 = 0x0001_0000;
const HEADER: usize = 92;
const ENTRY: usize = 128;
const PROTECTIVE: u8 = 0xee;

/// The CRC-32 of ISO 3309 and IEEE 802.3, reversed polynomial 0xEDB88320.
/// The specification says only "32-bit CRC". GPT tools use this one.
struct Crc32(u32);
static IEEE: [u32; 256] = crc_table(0xedb8_8320);
impl Crc32 {
    fn new() -> Self {
        Self(!0)
    }
    fn update(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = crc_step(&IEEE, self.0, b);
        }
    }
    fn value(&self) -> u32 {
        !self.0
    }
}

// Callers pass offsets that leave room for the field.
fn le32(b: &[u8], at: usize) -> u32 {
    let mut x = [0; 4];
    x.copy_from_slice(&b[at..at + 4]);
    u32::from_le_bytes(x)
}
fn le64(b: &[u8], at: usize) -> u64 {
    let mut x = [0; 8];
    x.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(x)
}

/// A GUID in its on-disk form. The first three fields are little-endian
/// (appendix A, table A.1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Guid(pub [u8; 16]);

impl Guid {
    /// The on-disk bytes of a GUID written as text, for constant tables.
    pub const fn parse(text: &str) -> Self {
        const fn hex(c: u8) -> u8 {
            match c {
                b'0'..=b'9' => c - b'0',
                b'A'..=b'F' => c - b'A' + 10,
                b'a'..=b'f' => c - b'a' + 10,
                _ => panic!("not a GUID"),
            }
        }
        let t = text.as_bytes();
        assert!(t.len() == 36 && t[8] == b'-' && t[13] == b'-' && t[18] == b'-' && t[23] == b'-');
        let mut b = [0; 16];
        let (mut i, mut n) = (0, 0);
        while i < 36 {
            if t[i] == b'-' {
                i += 1;
                continue;
            }
            b[n] = hex(t[i]) << 4 | hex(t[i + 1]);
            n += 1;
            i += 2;
        }
        Self([
            b[3], b[2], b[1], b[0], b[5], b[4], b[7], b[6], b[8], b[9], b[10], b[11], b[12], b[13],
            b[14], b[15],
        ])
    }
    fn at(b: &[u8], at: usize) -> Self {
        let mut g = [0; 16];
        g.copy_from_slice(&b[at..at + 16]);
        Self(g)
    }
    /// The common name of a partition type, if RealOS knows it.
    pub fn kind(&self) -> Option<&'static str> {
        TYPES.iter().find(|(g, _)| g == self).map(|&(_, name)| name)
    }
}

impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let b = &self.0;
        write!(
            f,
            "{:08X}-{:04X}-{:04X}-{:02X}{:02X}-",
            le32(b, 0),
            u16::from_le_bytes([b[4], b[5]]),
            u16::from_le_bytes([b[6], b[7]]),
            b[8],
            b[9]
        )?;
        b[10..].iter().try_for_each(|x| write!(f, "{x:02X}"))
    }
}

/// Partition types, as util-linux 2.42 `sfdisk --label gpt --list-types`
/// names them, shortened to fit the console.
const TYPES: [(Guid, &str); 12] = [
    (
        Guid::parse("C12A7328-F81F-11D2-BA4B-00A0C93EC93B"),
        "EFI system",
    ),
    (
        Guid::parse("21686148-6449-6E6F-744E-656564454649"),
        "BIOS boot",
    ),
    (
        Guid::parse("E3C9E316-0B5C-4DB8-817D-F92DF00215AE"),
        "Microsoft reserved",
    ),
    (
        Guid::parse("EBD0A0A2-B9E5-4433-87C0-68B6B72699C7"),
        "Microsoft data",
    ),
    (
        Guid::parse("DE94BBA4-06D1-4D40-A16A-BFD50179D6AC"),
        "Windows recovery",
    ),
    (
        Guid::parse("0657FD6D-A4AB-43C4-84E5-0933C84B4F4F"),
        "Linux swap",
    ),
    (
        Guid::parse("0FC63DAF-8483-4772-8E79-3D69D8477DE4"),
        "Linux filesystem",
    ),
    (
        Guid::parse("4F68BCE3-E8CD-4DB1-96E7-FBCAF984B709"),
        "Linux root",
    ),
    (
        Guid::parse("933AC7E1-2EB4-4F13-B844-0E14E2AEF915"),
        "Linux home",
    ),
    (
        Guid::parse("BC13C2FF-59E6-4262-A352-B275FD6F7172"),
        "Linux boot",
    ),
    (
        Guid::parse("E6D6D379-F507-44C2-A23C-238F2A3DF928"),
        "Linux LVM",
    ),
    (
        Guid::parse("A19D880F-05FC-4D3B-A006-743F0F84911E"),
        "Linux RAID",
    ),
];

/// A used entry of the partition entry array (section 5.3.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Partition {
    /// Position in the entry array, counted from 1 as other systems do.
    pub number: u32,
    pub kind: Guid,
    pub unique: Guid,
    pub first: u64,
    /// The last logical block, inclusive.
    pub last: u64,
    pub attributes: u64,
    name: [u8; 72],
}

impl Partition {
    const UNUSED: Self = Self {
        number: 0,
        kind: Guid([0; 16]),
        unique: Guid([0; 16]),
        first: 0,
        last: 0,
        attributes: 0,
        name: [0; 72],
    };
    /// Logical blocks in the partition.
    pub fn sectors(&self) -> u64 {
        self.last - self.first + 1
    }
    pub fn name(&self) -> Name<'_> {
        Name(&self.name)
    }
}

/// A partition's UTF-16 name up to its first NUL. Printable ASCII is
/// shown as it is and anything else as `?`.
pub struct Name<'a>(&'a [u8; 72]);

impl Name<'_> {
    pub fn is_empty(&self) -> bool {
        self.0[..2] == [0, 0]
    }
}

impl fmt::Display for Name<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let units = self
            .0
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c));
        for c in char::decode_utf16(units.take_while(|&u| u != 0)) {
            f.write_char(match c {
                Ok(c) if c == ' ' || c.is_ascii_graphic() => c,
                _ => '?',
            })?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Header {
    alternate: u64,
    first_usable: u64,
    last_usable: u64,
    disk: Guid,
    entries: u64,
    count: u32,
    entry_size: u32,
    array_crc: u32,
}

/// A drive's partitions, from one copy of its table.
#[derive(Clone, Copy, Debug)]
pub struct Table {
    pub disk: Guid,
    pub first_usable: u64,
    pub last_usable: u64,
    /// Entries the array has room for, used or not.
    pub slots: u32,
    /// The primary failed, so these come from the backup.
    pub from_backup: bool,
    /// What is wrong with the copy not used, if anything.
    pub damage: Option<&'static str>,
    len: usize,
    list: [Partition; MAX_PARTITIONS],
}

impl Table {
    pub fn partitions(&self) -> &[Partition] {
        &self.list[..self.len]
    }
    fn add(&mut self, number: u32, entry: &[u8], h: &Header) -> Result<()> {
        let kind = Guid::at(entry, 0);
        if kind == Guid::default() {
            return Ok(()); // Table 5.6: a zero type marks an unused entry.
        }
        let (first, last) = (le64(entry, 32), le64(entry, 40));
        if first > last {
            return Err("a partition ends before it starts");
        }
        if first < h.first_usable || last > h.last_usable {
            return Err("a partition is outside the usable space");
        }
        if self
            .partitions()
            .iter()
            .any(|p| first <= p.last && p.first <= last)
        {
            return Err("partitions overlap");
        }
        if self.len == MAX_PARTITIONS {
            return Err("more than 128 partitions");
        }
        let mut name = [0; 72];
        name.copy_from_slice(&entry[56..128]);
        self.list[self.len] = Partition {
            number,
            kind,
            unique: Guid::at(entry, 16),
            first,
            last,
            attributes: le64(entry, 48),
            name,
        };
        self.len += 1;
        Ok(())
    }
}

/// Read the partition table of a drive.
pub fn read(drive: &mut impl Sectors) -> Result<Table> {
    let size = drive.sector_size();
    if !(512..=CHUNK).contains(&size) || !size.is_power_of_two() {
        return Err("unsupported sector size");
    }
    let sectors = drive.sectors();
    if sectors < 3 {
        return Err(NONE);
    }
    let mut block = [0; CHUNK];
    drive.read(0, &mut block[..size])?;
    protective(&block[..size])?;
    let mut table = Table {
        disk: Guid::default(),
        first_usable: 0,
        last_usable: 0,
        slots: 0,
        from_backup: false,
        damage: None,
        len: 0,
        list: [Partition::UNUSED; MAX_PARTITIONS],
    };
    let used = match check(drive, 1, Some(&mut table)) {
        Ok(primary) => {
            table.damage = backup(drive, &primary).err();
            primary
        }
        Err(problem) => {
            // Report the primary's problem if the backup fails too.
            let backup = check(drive, sectors - 1, Some(&mut table)).map_err(|_| problem)?;
            table.from_backup = true;
            table.damage = Some(problem);
            backup
        }
    };
    table.disk = used.disk;
    table.first_usable = used.first_usable;
    table.last_usable = used.last_usable;
    table.slots = used.count;
    Ok(table)
}

/// LBA 0 must hold a record of type 0xEE (section 5.2.3). Like other
/// systems, RealOS also accepts a hybrid MBR with other records beside it.
fn protective(block: &[u8]) -> Result<()> {
    if block[510..512] != [0x55, 0xaa] {
        return Err(NONE);
    }
    if (0..4).any(|i| block[446 + 16 * i + 4] == PROTECTIVE) {
        Ok(())
    } else {
        Err(MBR)
    }
}

/// Check one header block read from `lba` (section 5.3.2).
fn header(block: &[u8], lba: u64, sectors: u64) -> Result<Header> {
    if &block[..8] != SIGNATURE {
        return Err("no GPT header");
    }
    if le32(block, 8) != REVISION {
        return Err("unsupported GPT revision");
    }
    let size = le32(block, 12) as usize;
    if !(HEADER..=block.len()).contains(&size) {
        return Err("bad GPT header size");
    }
    let mut crc = Crc32::new();
    crc.update(&block[..16]);
    crc.update(&[0; 4]);
    crc.update(&block[20..size]);
    if crc.value() != le32(block, 16) {
        return Err("GPT header checksum mismatch");
    }
    if le64(block, 24) != lba {
        return Err("GPT header in the wrong place");
    }
    let h = Header {
        alternate: le64(block, 32),
        first_usable: le64(block, 40),
        last_usable: le64(block, 48),
        disk: Guid::at(block, 56),
        entries: le64(block, 72),
        count: le32(block, 80),
        entry_size: le32(block, 84),
        array_crc: le32(block, 88),
    };
    // The usable range is on the drive and clear of LBA 0 and this header.
    if h.first_usable == 0
        || h.first_usable > h.last_usable
        || h.last_usable >= sectors
        || (h.first_usable..=h.last_usable).contains(&lba)
    {
        return Err("GPT usable space does not fit the drive");
    }
    // 128 x 2^n bytes (table 5.5), no larger than one read.
    if h.entry_size < ENTRY as u32 || !h.entry_size.is_power_of_two() || h.entry_size > CHUNK as u32
    {
        return Err("unsupported GPT entry size");
    }
    let bytes = u64::from(h.count) * u64::from(h.entry_size);
    if bytes > MAX_ARRAY {
        return Err("GPT entry array too large");
    }
    // Section 5.3.1: the primary array follows its header and ends before
    // the usable space. The backup array follows the usable space and ends
    // before its header.
    let end = h.entries.checked_add(bytes.div_ceil(block.len() as u64));
    let placed = if lba == 1 {
        h.entries > lba && end.is_some_and(|end| end <= h.first_usable)
    } else {
        h.entries > h.last_usable && end.is_some_and(|end| end <= lba)
    };
    if !placed {
        return Err("GPT entry array in the wrong place");
    }
    Ok(h)
}

/// Check the copy whose header is at `lba`. With a table, list its
/// partitions. A wrong checksum is reported before a bad entry.
fn check(drive: &mut impl Sectors, lba: u64, mut table: Option<&mut Table>) -> Result<Header> {
    let size = drive.sector_size();
    let mut buf = [0; CHUNK];
    drive.read(lba, &mut buf[..size])?;
    let h = header(&buf[..size], lba, drive.sectors())?;
    if let Some(t) = table.as_deref_mut() {
        t.len = 0;
    }
    let total = u64::from(h.count) * u64::from(h.entry_size);
    let mut crc = Crc32::new();
    let (mut done, mut number, mut problem) = (0, 0, None);
    while done < total {
        // CHUNK is a multiple of both the sector and the entry size, so
        // each read starts on a sector and holds whole entries.
        let len = (total - done).min(CHUNK as u64) as usize;
        drive.read(
            h.entries + done / size as u64,
            &mut buf[..len.next_multiple_of(size)],
        )?;
        crc.update(&buf[..len]);
        for entry in buf[..len].chunks_exact(h.entry_size as usize) {
            number += 1;
            if let (Some(t), None) = (table.as_deref_mut(), problem) {
                problem = t.add(number, entry, &h).err();
            }
        }
        done += len as u64;
    }
    if crc.value() != h.array_crc {
        return Err("GPT entry array checksum mismatch");
    }
    problem.map_or(Ok(h), Err)
}

/// Whether the backup that the primary names is valid and agrees with it.
fn backup(drive: &mut impl Sectors, primary: &Header) -> Result<()> {
    let at = primary.alternate;
    if at >= drive.sectors() {
        return Err("backup GPT beyond the end of the drive");
    }
    if at <= primary.last_usable {
        return Err("backup GPT in the wrong place");
    }
    let b = check(drive, at, None)?;
    let fields = |h: &Header| {
        (
            h.first_usable,
            h.last_usable,
            h.disk,
            h.count,
            h.entry_size,
            h.array_crc,
        )
    };
    if b.alternate != 1 || fields(&b) != fields(primary) {
        return Err("backup GPT differs from the primary");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::{format, string::String, vec, vec::Vec};

    const EFI: Guid = Guid::parse("C12A7328-F81F-11D2-BA4B-00A0C93EC93B");
    const LINUX: Guid = Guid::parse("0FC63DAF-8483-4772-8E79-3D69D8477DE4");
    const DISK: Guid = Guid::parse("00112233-4455-6677-8899-aabbccddeeff");
    const NONE: Guid = Guid([0; 16]);

    /// A drive in memory that records reads past its end.
    struct Image {
        size: usize,
        data: Vec<u8>,
        fail: Option<u64>,
        outside: bool,
    }
    impl Sectors for Image {
        fn sector_size(&self) -> usize {
            self.size
        }
        fn sectors(&self) -> u64 {
            (self.data.len() / self.size) as u64
        }
        fn read(&mut self, lba: u64, buf: &mut [u8]) -> Result<()> {
            assert!(buf.len().is_multiple_of(self.size), "partial sector");
            let n = (buf.len() / self.size) as u64;
            if self.fail.is_some_and(|f| (lba..lba + n).contains(&f)) {
                return Err("the disk reported an error");
            }
            let start = lba as usize * self.size;
            match self.data.get(start..start + buf.len()) {
                Some(src) => buf.copy_from_slice(src),
                None => self.outside = true,
            }
            Ok(())
        }
    }
    impl Image {
        fn header(&mut self, lba: u64) -> &mut [u8] {
            &mut self.data[lba as usize * self.size..][..self.size]
        }
        /// Change a header, then give it a correct checksum again.
        fn edit(&mut self, lba: u64, change: impl FnOnce(&mut [u8])) {
            let h = self.header(lba);
            change(h);
            let size = (le32(h, 12) as usize).clamp(HEADER, h.len());
            h[16..20].fill(0);
            let mut crc = Crc32::new();
            crc.update(&h[..size]);
            h[16..20].copy_from_slice(&crc.value().to_le_bytes());
        }
        fn read_table(&mut self) -> Result<Table> {
            let result = read(self);
            assert!(!self.outside, "read past the end of the drive");
            result
        }
    }

    fn name(text: &str) -> [u8; 72] {
        let mut out = [0; 72];
        for (i, u) in text.encode_utf16().take(36).enumerate() {
            out[2 * i..2 * i + 2].copy_from_slice(&u.to_le_bytes());
        }
        out
    }

    /// A drive with a protective MBR and both copies of a table of
    /// `count` 128-byte entries, the partitions in its first entries.
    fn image(size: usize, sectors: u64, count: u32, parts: &[(Guid, u64, u64, &str)]) -> Image {
        let array = (count as usize * ENTRY).div_ceil(size) as u64;
        let mut data = vec![0; sectors as usize * size];
        data[446 + 4] = PROTECTIVE;
        data[446 + 8..446 + 12].copy_from_slice(&1u32.to_le_bytes());
        let blocks = u32::try_from(sectors - 1).unwrap_or(u32::MAX);
        data[446 + 12..446 + 16].copy_from_slice(&blocks.to_le_bytes());
        data[510..512].copy_from_slice(&[0x55, 0xaa]);
        let mut entries = vec![0; count as usize * ENTRY];
        for (i, &(kind, first, last, text)) in parts.iter().enumerate() {
            let e = &mut entries[i * ENTRY..][..ENTRY];
            e[..16].copy_from_slice(&kind.0);
            e[16..32].fill(i as u8 + 1);
            e[32..40].copy_from_slice(&first.to_le_bytes());
            e[40..48].copy_from_slice(&last.to_le_bytes());
            e[56..128].copy_from_slice(&name(text));
        }
        let mut crc = Crc32::new();
        crc.update(&entries);
        let mut img = Image {
            size,
            data,
            fail: None,
            outside: false,
        };
        let (first, last) = (2 + array, sectors - 2 - array);
        for (at, alternate, array_at) in [(1, sectors - 1, 2), (sectors - 1, 1, last + 1)] {
            let start = array_at as usize * size;
            img.data[start..start + entries.len()].copy_from_slice(&entries);
            img.edit(at, |h| {
                h[..8].copy_from_slice(SIGNATURE);
                h[8..12].copy_from_slice(&REVISION.to_le_bytes());
                h[12..16].copy_from_slice(&(HEADER as u32).to_le_bytes());
                h[24..32].copy_from_slice(&at.to_le_bytes());
                h[32..40].copy_from_slice(&alternate.to_le_bytes());
                h[40..48].copy_from_slice(&first.to_le_bytes());
                h[48..56].copy_from_slice(&last.to_le_bytes());
                h[56..72].copy_from_slice(&DISK.0);
                h[72..80].copy_from_slice(&array_at.to_le_bytes());
                h[80..84].copy_from_slice(&count.to_le_bytes());
                h[84..88].copy_from_slice(&(ENTRY as u32).to_le_bytes());
                h[88..92].copy_from_slice(&crc.value().to_le_bytes());
            });
        }
        img
    }

    /// A 64-sector drive with an 8-entry table, small enough to corrupt
    /// every byte. The primary array is at LBA 2-3, usable space at 4-60,
    /// the backup array at 61-62 and the backup header at 63.
    fn small() -> Image {
        image(512, 64, 8, &[(EFI, 4, 19, "EFI"), (LINUX, 20, 60, "root")])
    }

    fn listed(t: &Table) -> Vec<(u32, Guid, u64, u64, String)> {
        let p = t.partitions().iter();
        p.map(|p| (p.number, p.kind, p.first, p.last, format!("{}", p.name())))
            .collect()
    }

    #[test]
    fn crc32_matches_the_check_value() {
        let mut crc = Crc32::new();
        crc.update(b"123456789");
        assert_eq!(crc.value(), 0xcbf4_3926);
    }

    #[test]
    fn guids_keep_the_mixed_endian_layout() {
        let disk = [
            0x28, 0x73, 0x2a, 0xc1, 0x1f, 0xf8, 0xd2, 0x11, 0xba, 0x4b, 0x00, 0xa0, 0xc9, 0x3e,
            0xc9, 0x3b,
        ];
        assert_eq!(EFI, Guid(disk));
        for (guid, _) in TYPES {
            assert_eq!(Guid::parse(&format!("{guid}")), guid);
        }
        assert_eq!(format!("{DISK}"), "00112233-4455-6677-8899-AABBCCDDEEFF");
        assert_eq!(
            (EFI.kind(), LINUX.kind(), DISK.kind()),
            (Some("EFI system"), Some("Linux filesystem"), None)
        );
    }

    #[test]
    fn valid_tables_list_their_partitions() {
        for size in [512, 4096] {
            let mib = (1 << 20) / size as u64;
            let sectors = 64 * mib;
            let array = 16384 / size as u64;
            let mut img = image(
                size,
                sectors,
                128,
                &[
                    (EFI, mib, 33 * mib - 1, "EFI"),
                    (NONE, 0, 0, ""),
                    (LINUX, 33 * mib, 62 * mib - 1, "root"),
                ],
            );
            let t = img.read_table().unwrap();
            assert_eq!((t.from_backup, t.damage), (false, None));
            assert_eq!(
                (t.disk, t.slots, t.first_usable, t.last_usable),
                (DISK, 128, 2 + array, sectors - 2 - array)
            );
            assert_eq!(
                listed(&t),
                [
                    (1, EFI, mib, 33 * mib - 1, "EFI".into()),
                    (3, LINUX, 33 * mib, 62 * mib - 1, "root".into())
                ]
            );
            assert_eq!(t.partitions()[0].sectors(), 32 * mib);
            assert_eq!(t.partitions()[1].unique, Guid([3; 16]));
        }
    }

    #[test]
    fn names_show_printable_ascii() {
        let p = |text: &str| {
            let mut p = Partition::UNUSED;
            p.name = name(text);
            (format!("{}", p.name()), p.name().is_empty())
        };
        assert_eq!(p(""), (String::new(), true));
        assert_eq!(
            p("Basic data partition"),
            ("Basic data partition".into(), false)
        );
        assert_eq!(p("Café\u{1F600}\tend"), ("Caf???end".into(), false));
        assert_eq!(p("a\0b"), ("a".into(), false));
        let long = "x".repeat(40);
        assert_eq!(p(&long).0, "x".repeat(36));
        // A lone surrogate is not a character.
        let mut lone = Partition::UNUSED;
        lone.name[..4].copy_from_slice(&[0x00, 0xd8, b'A', 0]);
        assert_eq!(format!("{}", lone.name()), "?A");
    }

    #[test]
    fn every_byte_of_one_copy_can_fail_without_losing_the_table() {
        let good = listed(&small().read_table().unwrap());
        // Primary header at LBA 1, its array at LBA 2-3.
        for at in (512..512 + HEADER).chain(1024..1024 + 8 * ENTRY) {
            let mut img = small();
            img.data[at] ^= 1;
            let t = img.read_table().unwrap();
            assert!(t.from_backup && t.damage.is_some(), "{at}");
            assert_eq!(listed(&t), good);
        }
        // Backup array at LBA 61-62, header at LBA 63.
        for at in (61 * 512..61 * 512 + 8 * ENTRY).chain(63 * 512..63 * 512 + HEADER) {
            let mut img = small();
            img.data[at] ^= 1;
            let t = img.read_table().unwrap();
            assert!(!t.from_backup && t.damage.is_some(), "{at}");
            assert_eq!(listed(&t), good);
        }
        // Only the signature and the 0xEE type matter in LBA 0.
        for at in 0..512 {
            let mut img = small();
            img.data[at] ^= 1;
            assert_eq!(
                img.read_table().is_ok(),
                ![450, 510, 511].contains(&at),
                "{at}"
            );
        }
    }

    #[test]
    fn every_corruption_and_truncation_is_handled_without_panic() {
        // Every byte of the MBR, both headers and both arrays.
        for at in (0..4 * 512).chain(61 * 512..64 * 512) {
            for value in [0, 0xff, 0x80, 0x7f] {
                let mut img = small();
                img.data[at] = value;
                let _ = img.read_table();
                // Header fields that pass the checksum reach deeper checks.
                for lba in [1, 63] {
                    let mut img = small();
                    if (lba as usize * 512..lba as usize * 512 + HEADER).contains(&at) {
                        img.edit(lba, |h| h[at % 512] = value);
                        let _ = img.read_table();
                    }
                }
            }
        }
        let good = listed(&small().read_table().unwrap());
        for sectors in 0..=64 {
            let mut img = small();
            img.data.truncate(sectors * 512);
            let result = img.read_table();
            match sectors {
                0..=60 => assert!(result.is_err(), "{sectors}"),
                61..=63 => assert_eq!(
                    result.unwrap().damage,
                    Some("backup GPT beyond the end of the drive")
                ),
                _ => assert_eq!(listed(&result.unwrap()), good),
            }
        }
    }

    #[test]
    fn header_fields_are_checked() {
        let fault = |change: fn(&mut [u8])| {
            let mut img = small();
            img.header(63).fill(0); // no backup to fall back on
            img.edit(1, change);
            img.read_table().map(|_| ())
        };
        type Case = (fn(&mut [u8]), Result<()>);
        let cases: [Case; 16] = [
            (|_| {}, Ok(())),
            (|h| h[0] = b'X', Err("no GPT header")),
            (|h| h[8] = 1, Err("unsupported GPT revision")),
            (|h| h[12] = 91, Err("bad GPT header size")),
            (
                |h| h[12..16].copy_from_slice(&513u32.to_le_bytes()),
                Err("bad GPT header size"),
            ),
            (|h| h[12..16].copy_from_slice(&512u32.to_le_bytes()), Ok(())),
            (|h| h[24] = 2, Err("GPT header in the wrong place")),
            (
                |h| h[40] = 0,
                Err("GPT usable space does not fit the drive"),
            ),
            (
                |h| h[40] = 1,
                Err("GPT usable space does not fit the drive"),
            ),
            (
                |h| h[48] = 64,
                Err("GPT usable space does not fit the drive"),
            ),
            (
                |h| h[40] = 61,
                Err("GPT usable space does not fit the drive"),
            ),
            (|h| h[84] = 100, Err("unsupported GPT entry size")),
            (
                |h| h[84..88].copy_from_slice(&8192u32.to_le_bytes()),
                Err("unsupported GPT entry size"),
            ),
            (|h| h[80..84].fill(0xff), Err("GPT entry array too large")),
            (|h| h[72] = 1, Err("GPT entry array in the wrong place")),
            (
                |h| h[72..80].fill(0xff),
                Err("GPT entry array in the wrong place"),
            ),
        ];
        for (i, (change, expected)) in cases.into_iter().enumerate() {
            assert_eq!(fault(change), expected, "case {i}");
        }
        // An array that runs into the usable space, and a wrong array CRC.
        assert_eq!(
            fault(|h| h[72] = 3),
            Err("GPT entry array in the wrong place")
        );
        assert_eq!(
            fault(|h| h[88] ^= 1),
            Err("GPT entry array checksum mismatch")
        );
        // A table with no entries is valid and empty.
        let mut img = small();
        img.edit(1, |h| h[80..84].fill(0));
        img.edit(63, |h| h[80..84].fill(0));
        for lba in [1, 63] {
            img.edit(lba, |h| {
                h[88..92].copy_from_slice(&Crc32::new().value().to_le_bytes())
            });
        }
        let t = img.read_table().unwrap();
        assert_eq!((t.partitions().len(), t.slots, t.damage), (0, 0, None));
    }

    #[test]
    fn bad_entries_make_a_copy_invalid() {
        let bad =
            |parts: &[(Guid, u64, u64, &str)]| image(512, 64, 8, parts).read_table().map(|_| ());
        assert_eq!(bad(&[(EFI, 4, 60, "")]), Ok(()));
        assert_eq!(
            bad(&[(EFI, 4, 20, ""), (LINUX, 20, 30, "")]),
            Err("partitions overlap")
        );
        assert_eq!(
            bad(&[(EFI, 10, 20, ""), (LINUX, 4, 59, "")]),
            Err("partitions overlap")
        );
        assert_eq!(
            bad(&[(EFI, 3, 20, "")]),
            Err("a partition is outside the usable space")
        );
        assert_eq!(
            bad(&[(EFI, 4, 61, "")]),
            Err("a partition is outside the usable space")
        );
        assert_eq!(
            bad(&[(EFI, 20, 19, "")]),
            Err("a partition ends before it starts")
        );
        // A bad entry in one copy only falls back to the other.
        let mut img = small();
        let entry = 2 * 512 + ENTRY + 40;
        img.data[entry..entry + 8].copy_from_slice(&100u64.to_le_bytes());
        let mut crc = Crc32::new();
        crc.update(&img.data[1024..1024 + 8 * ENTRY]);
        img.edit(1, |h| h[88..92].copy_from_slice(&crc.value().to_le_bytes()));
        let t = img.read_table().unwrap();
        assert_eq!(
            (t.from_backup, t.damage),
            (true, Some("a partition is outside the usable space"))
        );
        // At most 128 partitions are listed.
        let parts: Vec<_> = (0..129).map(|i| (LINUX, 100 + i, 100 + i, "")).collect();
        let mut img = image(512, 400, 256, &parts);
        assert_eq!(
            img.read_table().map(|_| ()),
            Err("more than 128 partitions")
        );
        let mut img = image(512, 400, 256, &parts[..128]);
        assert_eq!(img.read_table().unwrap().partitions().len(), 128);
    }

    #[test]
    fn the_backup_is_checked_against_the_primary() {
        let damage = |change: fn(&mut Image)| {
            let mut img = small();
            change(&mut img);
            let t = img.read_table().unwrap();
            assert!(!t.from_backup);
            t.damage
        };
        assert_eq!(damage(|_| {}), None);
        assert_eq!(damage(|img| img.header(63).fill(0)), Some("no GPT header"));
        assert_eq!(
            damage(|img| img.edit(1, |h| h[32] = 64)),
            Some("backup GPT beyond the end of the drive")
        );
        assert_eq!(
            damage(|img| img.edit(1, |h| h[32] = 59)),
            Some("backup GPT in the wrong place")
        );
        assert_eq!(
            damage(|img| img.edit(63, |h| h[56] ^= 1)),
            Some("backup GPT differs from the primary")
        );
        assert_eq!(
            damage(|img| img.edit(63, |h| h[32] = 2)),
            Some("backup GPT differs from the primary")
        );
        // Without a primary, the backup at the last LBA is used.
        let mut img = small();
        img.header(1).fill(0);
        let t = img.read_table().unwrap();
        assert_eq!(
            (t.from_backup, t.damage, t.partitions().len()),
            (true, Some("no GPT header"), 2)
        );
    }

    #[test]
    fn drives_without_a_gpt_are_named() {
        let mut blank = Image {
            size: 512,
            data: vec![0; 64 * 512],
            fail: None,
            outside: false,
        };
        assert_eq!(blank.read_table().map(|_| ()), Err("no partition table"));
        let mut mbr = small();
        mbr.data[450] = 0x83;
        assert_eq!(
            mbr.read_table().map(|_| ()),
            Err("MBR partitions only, not GPT")
        );
        // A hybrid MBR keeps its 0xEE record beside others.
        let mut hybrid = small();
        hybrid.data[450] = 0x0c;
        hybrid.data[466] = PROTECTIVE;
        assert!(hybrid.read_table().is_ok());
        let mut tiny = small();
        tiny.data.truncate(2 * 512);
        assert_eq!(tiny.read_table().map(|_| ()), Err("no partition table"));
        for size in [256, 8192, 1536] {
            let mut odd = Image {
                size,
                data: vec![0; 64 * size],
                fail: None,
                outside: false,
            };
            assert_eq!(odd.read_table().map(|_| ()), Err("unsupported sector size"));
        }
    }

    #[test]
    fn read_errors_are_reported() {
        let mut img = small();
        img.fail = Some(0);
        assert_eq!(
            img.read_table().map(|_| ()),
            Err("the disk reported an error")
        );
        for (lba, backup) in [(1, true), (2, true), (61, false), (63, false)] {
            let mut img = small();
            img.fail = Some(lba);
            let t = img.read_table().unwrap();
            assert_eq!(
                (t.from_backup, t.damage),
                (backup, Some("the disk reported an error")),
                "{lba}"
            );
        }
    }

    /// List the partitions of a disk image or a copy of a drive's first
    /// and last sectors: `REALOS_GPT=disk.img cargo test --lib
    /// gpt::tests::replay -- --ignored --nocapture`. Set REALOS_SECTOR=4096
    /// for 4 KiB sectors. Keep images of real drives out of Git.
    #[test]
    #[ignore]
    fn replay() {
        let path = std::env::var("REALOS_GPT").expect("set REALOS_GPT");
        let size = std::env::var("REALOS_SECTOR").map_or(512, |s| s.parse().unwrap());
        let mut img = Image {
            size,
            data: std::fs::read(&path).expect("readable image"),
            fail: None,
            outside: false,
        };
        let t = img.read_table();
        let Ok(t) = t else {
            std::println!("{path}: {t:?}");
            return;
        };
        std::println!(
            "{path}: disk {}, usable {}-{}, {} slots, backup used {}, damage {:?}",
            t.disk,
            t.first_usable,
            t.last_usable,
            t.slots,
            t.from_backup,
            t.damage
        );
        for p in t.partitions() {
            std::println!(
                "{:>3} {:>10} {:>10} {} {:?} \"{}\"",
                p.number,
                p.first,
                p.last,
                p.kind,
                p.kind.kind(),
                p.name()
            );
        }
    }
}
