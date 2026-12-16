//! RealOS's own disk format. A save never overwrites the snapshot that the
//! newest valid header describes, so losing power at any moment leaves the
//! previous save readable.
//!
//! Block 0 is the header of slot 0 and block 1 the header of slot 1. The
//! slots follow, each `slot_blocks` long. A save writes the complete file
//! tree into the slot not in use, flushes the drive, then writes that
//! slot's header with the next sequence number and flushes again. Loading
//! takes the newest header whose own checksum and snapshot checksum both
//! match. CRC-32C (Castagnoli) detects damage.
//!
//! Probing reads the two headers and checks their snapshots. Formatting
//! requires a blank disk small enough to check in full.
pub use crate::files::DAMAGED;
use crate::files::RamFiles;
use alloc::vec::Vec;

/// Bytes in one block. Drivers translate to the drive's sector size.
pub const BLOCK: usize = 4096;
/// Smallest disk RealOS formats: 1 MiB.
pub const MIN_BLOCKS: u64 = 256;
/// Largest slot: 128 MiB, twice the largest kernel heap. Blocks past the
/// volume are never touched.
pub const MAX_SLOT_BLOCKS: u64 = 32768;
// Blocks moved per disk request.
const CHUNK: usize = 16;
const MAGIC: [u8; 8] = *b"RealOSfs";
const VERSION: u32 = 1;
const HEADER: usize = 48;
type Result<T> = core::result::Result<T, &'static str>;

/// A block device. Errors are short phrases from the driver.
pub trait Disk {
    /// Capacity in blocks.
    fn blocks(&self) -> u64;
    /// `buf` holds a whole number of blocks.
    fn read(&mut self, block: u64, buf: &mut [u8]) -> Result<()>;
    /// `buf` holds a whole number of blocks.
    fn write(&mut self, block: u64, buf: &[u8]) -> Result<()>;
    /// Return once every completed write is durable.
    fn flush(&mut self) -> Result<()>;
}

/// The lookup table of a reflected CRC-32 with this reversed polynomial.
pub(crate) const fn crc_table(polynomial: u32) -> [u32; 256] {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ polynomial
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}
/// One byte of a reflected CRC-32.
pub(crate) fn crc_step(table: &[u32; 256], crc: u32, byte: u8) -> u32 {
    table[((crc ^ u32::from(byte)) & 0xff) as usize] ^ (crc >> 8)
}

/// CRC-32C, reflected polynomial 0x82F63B78, as used by iSCSI and ext4.
#[derive(Clone, Copy)]
pub struct Crc(u32);
static TABLE: [u32; 256] = crc_table(0x82f6_3b78);
impl Crc {
    pub const fn new() -> Self {
        Self(!0)
    }
    pub fn update(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = crc_step(&TABLE, self.0, b);
        }
    }
    pub fn value(self) -> u32 {
        !self.0
    }
}
impl Default for Crc {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Header {
    slot: u32,
    sequence: u64,
    length: u64,
    slot_blocks: u64,
    crc: u32,
}
impl Header {
    fn encode(&self) -> [u8; HEADER] {
        let mut h = [0; HEADER];
        h[..8].copy_from_slice(&MAGIC);
        h[8..12].copy_from_slice(&VERSION.to_le_bytes());
        h[12..16].copy_from_slice(&self.slot.to_le_bytes());
        h[16..24].copy_from_slice(&self.sequence.to_le_bytes());
        h[24..32].copy_from_slice(&self.length.to_le_bytes());
        h[32..40].copy_from_slice(&self.slot_blocks.to_le_bytes());
        h[40..44].copy_from_slice(&self.crc.to_le_bytes());
        let mut crc = Crc::new();
        crc.update(&h[..44]);
        h[44..48].copy_from_slice(&crc.value().to_le_bytes());
        h
    }
}

// What a header block holds.
enum Seen {
    Empty,
    Foreign,
    Damaged,
    Valid(Header),
}
fn classify(block: &[u8], slot: u32, disk: u64) -> Seen {
    if block.iter().all(|&b| b == 0) {
        return Seen::Empty;
    }
    if block[..8] != MAGIC {
        return Seen::Foreign;
    }
    let u32_at = |i: usize| u32::from_le_bytes(block[i..i + 4].try_into().unwrap());
    let u64_at = |i: usize| u64::from_le_bytes(block[i..i + 8].try_into().unwrap());
    let header = Header {
        slot: u32_at(12),
        sequence: u64_at(16),
        length: u64_at(24),
        slot_blocks: u64_at(32),
        crc: u32_at(40),
    };
    let mut crc = Crc::new();
    crc.update(&block[..44]);
    if crc.value() != u32_at(44) {
        return Seen::Damaged;
    }
    if u32_at(8) != VERSION {
        return Seen::Foreign;
    }
    if header.slot != slot
        || !(1..=MAX_SLOT_BLOCKS).contains(&header.slot_blocks)
        || 2 + 2 * header.slot_blocks > disk
        || header.length < 4
        || header.length > header.slot_blocks * BLOCK as u64
    {
        return Seen::Damaged;
    }
    Seen::Valid(header)
}

/// A formatted disk: where the newest snapshot is and how big slots are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Volume {
    current: Option<u32>,
    sequence: u64,
    slot_blocks: u64,
    length: u64,
    crc: u32,
}
impl Volume {
    /// Saves since formatting.
    pub fn sequence(&self) -> u64 {
        self.sequence
    }
    /// Bytes in the newest snapshot.
    pub fn used(&self) -> u64 {
        self.length
    }
    /// Largest snapshot a slot holds.
    pub fn capacity(&self) -> u64 {
        self.slot_blocks * BLOCK as u64
    }
    fn start(&self, slot: u32) -> u64 {
        2 + u64::from(slot) * self.slot_blocks
    }
}

/// What a disk holds, judged from its headers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// Both header blocks are zero. Formatting checks the rest.
    Unformatted,
    /// Data RealOS does not recognize.
    Foreign,
    /// RealOS headers without any complete snapshot.
    Damaged,
    TooSmall,
    Ready(Volume),
}

// Reads a slot's snapshot in chunks, exactly `length` bytes.
struct Reader<'d, D: Disk> {
    disk: &'d mut D,
    next: u64,
    remaining: u64,
    buf: Vec<u8>,
    at: usize,
}
impl<'d, D: Disk> Reader<'d, D> {
    fn new(disk: &'d mut D, volume: &Volume, slot: u32, length: u64) -> Result<Self> {
        let mut buf = Vec::new();
        buf.try_reserve_exact(CHUNK * BLOCK)
            .map_err(|_| "out of memory")?;
        Ok(Self {
            disk,
            next: volume.start(slot),
            remaining: length,
            buf,
            at: 0,
        })
    }
    fn fill(&mut self, mut out: &mut [u8]) -> Result<()> {
        if out.len() as u64 > self.remaining {
            return Err(DAMAGED);
        }
        self.remaining -= out.len() as u64;
        while !out.is_empty() {
            if self.at == self.buf.len() {
                let pending = self.remaining + out.len() as u64;
                let blocks = pending.div_ceil(BLOCK as u64).min(CHUNK as u64) as usize;
                self.buf.clear();
                self.buf.resize(blocks * BLOCK, 0);
                self.disk.read(self.next, &mut self.buf)?;
                self.next += blocks as u64;
                self.at = 0;
            }
            let n = out.len().min(self.buf.len() - self.at);
            out[..n].copy_from_slice(&self.buf[self.at..self.at + n]);
            self.at += n;
            out = &mut out[n..];
        }
        Ok(())
    }
}

fn snapshot_crc(disk: &mut impl Disk, volume: &Volume, h: &Header) -> Result<u32> {
    let mut reader = Reader::new(disk, volume, h.slot, h.length)?;
    let mut crc = Crc::new();
    let mut chunk = [0; 512];
    while reader.remaining > 0 {
        let n = reader.remaining.min(chunk.len() as u64) as usize;
        reader.fill(&mut chunk[..n])?;
        crc.update(&chunk[..n]);
    }
    Ok(crc.value())
}

/// Classify a disk from its headers and verify the newest snapshot.
/// Reading is the only disk access.
pub fn probe(disk: &mut impl Disk) -> Result<Found> {
    let blocks = disk.blocks();
    if blocks < MIN_BLOCKS {
        return Ok(Found::TooSmall);
    }
    let mut both = [0; 2 * BLOCK];
    disk.read(0, &mut both)?;
    let seen = [
        classify(&both[..BLOCK], 0, blocks),
        classify(&both[BLOCK..], 1, blocks),
    ];
    // A stale RealOS header must never authorize overwriting other data
    // (for example, a new partition table in block zero).
    match &seen {
        [Seen::Foreign, _] | [_, Seen::Foreign] => return Ok(Found::Foreign),
        [Seen::Empty, Seen::Empty] => return Ok(Found::Unformatted),
        [Seen::Valid(a), Seen::Valid(b)] if a.slot_blocks != b.slot_blocks => {
            return Ok(Found::Damaged);
        }
        _ => {}
    }
    let mut valid = seen.map(|s| match s {
        Seen::Valid(h) => Some(h),
        _ => None,
    });
    valid.sort_unstable_by_key(|h| core::cmp::Reverse(h.map(|h| h.sequence)));
    for h in valid.into_iter().flatten() {
        let volume = Volume {
            current: Some(h.slot),
            sequence: h.sequence,
            slot_blocks: h.slot_blocks,
            length: h.length,
            crc: h.crc,
        };
        match snapshot_crc(disk, &volume, &h) {
            Ok(crc) if crc == h.crc => return Ok(Found::Ready(volume)),
            Ok(_) | Err(DAMAGED) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(Found::Damaged)
}

/// Read the newest snapshot found by probe().
pub fn load(disk: &mut impl Disk, volume: &Volume) -> Result<RamFiles> {
    let slot = volume.current.ok_or(DAMAGED)?;
    let mut reader = Reader::new(disk, volume, slot, volume.length)?;
    // Check the bytes actually decoded, even if the earlier probe succeeded.
    let mut crc = Crc::new();
    let files = RamFiles::restore(&mut |out| {
        reader.fill(out)?;
        crc.update(out);
        Ok(())
    })?;
    if reader.remaining != 0 || crc.value() != volume.crc {
        return Err(DAMAGED);
    }
    Ok(files)
}

/// On error the earlier snapshot remains intact and `volume` still
/// describes it. A failed final flush may also have persisted the new one.
pub fn save(disk: &mut impl Disk, volume: &mut Volume, files: &RamFiles) -> Result<()> {
    let sequence = volume.sequence.checked_add(1).ok_or("save counter full")?;
    let length = files.snapshot_len();
    if length > volume.capacity() {
        return Err("disk full");
    }
    let target = volume.current.map_or(0, |s| 1 - s);
    let mut buf = Vec::new();
    buf.try_reserve_exact(CHUNK * BLOCK)
        .map_err(|_| "out of memory")?;
    let mut next = volume.start(target);
    let mut crc = Crc::new();
    let mut put = |mut bytes: &[u8], buf: &mut Vec<u8>| -> Result<()> {
        crc.update(bytes);
        while !bytes.is_empty() {
            let n = bytes.len().min(CHUNK * BLOCK - buf.len());
            buf.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
            if buf.len() == CHUNK * BLOCK {
                disk.write(next, buf)?;
                next += CHUNK as u64;
                buf.clear();
            }
        }
        Ok(())
    };
    files.snapshot(&mut |bytes| put(bytes, &mut buf))?;
    let crc = crc.value();
    if !buf.is_empty() {
        buf.resize(buf.len().next_multiple_of(BLOCK), 0);
        disk.write(next, &buf)?;
    }
    disk.flush()?;
    let header = Header {
        slot: target,
        sequence,
        length,
        slot_blocks: volume.slot_blocks,
        crc,
    };
    buf.clear();
    buf.extend_from_slice(&header.encode());
    buf.resize(BLOCK, 0);
    disk.write(u64::from(target), &buf)?;
    disk.flush()?;
    *volume = Volume {
        current: Some(target),
        sequence: header.sequence,
        slot_blocks: header.slot_blocks,
        length,
        crc,
    };
    Ok(())
}

// Two equal slots after the headers, each at most MAX_SLOT_BLOCKS.
fn slot_blocks(disk: u64) -> u64 {
    ((disk - 2) / 2).min(MAX_SLOT_BLOCKS)
}

/// Format an unformatted disk and save `files` as its first snapshot.
/// Refuses unless every block of the disk reads as zero.
pub fn format(disk: &mut impl Disk, files: &RamFiles) -> Result<Volume> {
    if probe(disk)? != Found::Unformatted {
        return Err("only an empty disk can be formatted");
    }
    let end = disk.blocks();
    if end > 2 + 2 * MAX_SLOT_BLOCKS {
        return Err("disk too large to check for formatting");
    }
    let slot_blocks = slot_blocks(end);
    let mut buf = Vec::new();
    buf.try_reserve_exact(CHUNK * BLOCK)
        .map_err(|_| "out of memory")?;
    let mut at = 0;
    while at < end {
        let n = (end - at).min(CHUNK as u64) as usize;
        buf.clear();
        buf.resize(n * BLOCK, 0);
        disk.read(at, &mut buf)?;
        if buf.iter().any(|&b| b != 0) {
            return Err("the disk holds other data");
        }
        at += n as u64;
    }
    let mut volume = Volume {
        current: None,
        sequence: 0,
        slot_blocks,
        length: 0,
        crc: 0,
    };
    save(disk, &mut volume, files)?;
    Ok(volume)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use crate::{Key, scarce};
    use std::{
        format,
        string::{String, ToString},
        vec,
        vec::Vec,
    };

    // A drive with a volatile write cache. Writes wait in `pending` until
    // flush(). A power cut may persist any subset of them.
    #[derive(Default)]
    struct Drive {
        stored: Vec<u8>,
        pending: Vec<(u64, Vec<u8>)>,
        // Fail the write or flush request with this index, from zero.
        fail_write: Option<usize>,
        fail_flush: Option<usize>,
        writes: usize,
        flushes: usize,
    }
    impl Drive {
        fn new(blocks: usize) -> Self {
            Self {
                stored: vec![0; blocks * BLOCK],
                ..Self::default()
            }
        }
        fn persist(&mut self, keep: impl Fn(usize) -> bool) {
            for (i, (block, data)) in core::mem::take(&mut self.pending).into_iter().enumerate() {
                if keep(i) {
                    let at = block as usize * BLOCK;
                    self.stored[at..at + data.len()].copy_from_slice(&data);
                }
            }
        }
        // Count requests from here, failing the chosen one.
        fn arm(&mut self, write: Option<usize>, flush: Option<usize>) {
            (self.fail_write, self.fail_flush) = (write, flush);
            (self.writes, self.flushes) = (0, 0);
        }
    }
    impl Disk for Drive {
        fn blocks(&self) -> u64 {
            (self.stored.len() / BLOCK) as u64
        }
        fn read(&mut self, block: u64, buf: &mut [u8]) -> Result<()> {
            assert!(buf.len().is_multiple_of(BLOCK));
            let at = block as usize * BLOCK;
            let end = at + buf.len();
            buf.copy_from_slice(self.stored.get(at..end).ok_or("read past the end")?);
            // The cache returns its newest data.
            for (b, data) in &self.pending {
                let (lo, hi) = (*b as usize * BLOCK, *b as usize * BLOCK + data.len());
                let (from, to) = (lo.max(at), hi.min(end));
                if from < to {
                    buf[from - at..to - at].copy_from_slice(&data[from - lo..to - lo]);
                }
            }
            Ok(())
        }
        fn write(&mut self, block: u64, buf: &[u8]) -> Result<()> {
            assert!(buf.len().is_multiple_of(BLOCK));
            assert!(block as usize * BLOCK + buf.len() <= self.stored.len());
            self.writes += 1;
            if self.fail_write == Some(self.writes - 1) {
                return Err("injected write error");
            }
            self.pending.push((block, buf.to_vec()));
            Ok(())
        }
        fn flush(&mut self) -> Result<()> {
            self.flushes += 1;
            if self.fail_flush == Some(self.flushes - 1) {
                return Err("injected flush error");
            }
            self.persist(|_| true);
            Ok(())
        }
    }

    // Replace the file's text, creating it if needed.
    fn write(fs: &mut RamFiles, path: &str, text: &str) {
        let _ = fs.remove(path);
        let mut doc = fs.open(path).unwrap();
        for b in text.bytes() {
            doc.edit(if b == b'\n' { Key::Enter } else { Key::Text(b) })
                .unwrap();
        }
        fs.save(path, &mut doc).unwrap();
    }
    // Every directory and file, with its text, in a canonical order.
    fn contents(fs: &RamFiles) -> Vec<String> {
        let mut seen = Vec::new();
        let mut dirs = vec![String::new()];
        while let Some(dir) = dirs.pop() {
            let listing = if dir.is_empty() { "/" } else { &dir };
            for entry in fs.list(listing).unwrap().1 {
                let path = format!("{dir}/{}", entry.name);
                if entry.size.is_none() {
                    seen.push(format!("{path}/"));
                    dirs.push(path);
                } else {
                    seen.push(format!("{path}={}", fs.read(&path).unwrap()));
                }
            }
        }
        seen.sort();
        seen
    }
    fn sample() -> RamFiles {
        let mut fs = RamFiles::default();
        fs.make_dir("notes").unwrap();
        fs.make_dir("notes/2026").unwrap();
        write(&mut fs, "notes/2026/day1.txt", "First night.\nClear sky.\n");
        write(&mut fs, "empty.txt", "");
        write(&mut fs, "gone.txt", "removed");
        fs.make_dir("a").unwrap();
        fs.remove("gone.txt").unwrap();
        // Reuses the freed slot, below its parent's index.
        write(&mut fs, "a/late.txt", "child before parent");
        fs.change_dir("notes").unwrap();
        fs
    }
    fn mounted(drive: &mut Drive) -> (Volume, RamFiles) {
        let Found::Ready(volume) = probe(drive).unwrap() else {
            panic!("no snapshot");
        };
        (volume, load(drive, &volume).unwrap())
    }

    #[test]
    fn crc32c_matches_the_check_value() {
        let mut crc = Crc::new();
        crc.update(b"123456789");
        assert_eq!(crc.value(), 0xe306_9283);
    }

    #[test]
    fn a_formatted_disk_round_trips_the_tree() {
        let mut drive = Drive::new(1024);
        assert_eq!(probe(&mut drive), Ok(Found::Unformatted));
        let fs = sample();
        let volume = format(&mut drive, &fs).unwrap();
        assert_eq!((volume.sequence(), volume.capacity()), (1, 511 * 4096));
        let (found, mut back) = mounted(&mut drive);
        assert_eq!(found, volume);
        assert_eq!(found.used(), fs.snapshot_len());
        assert_eq!(contents(&back), contents(&fs));
        assert_eq!(back.location().to_string(), "/");
        assert_eq!(back.file_count(), 3);
        // The restored tree keeps working, including the freed slot.
        write(&mut back, "a/new.txt", "x");
        back.remove("a/late.txt").unwrap();
        back.change_dir("notes/2026").unwrap();
        assert_eq!(back.read("day1.txt"), Ok("First night.\nClear sky.\n"));
    }

    #[test]
    fn saves_alternate_slots_and_keep_the_newest() {
        let mut drive = Drive::new(512);
        let mut fs = RamFiles::default();
        let mut volume = format(&mut drive, &fs).unwrap();
        for i in 0..5u64 {
            write(&mut fs, "count.txt", &i.to_string());
            save(&mut drive, &mut volume, &fs).unwrap();
            let (found, back) = mounted(&mut drive);
            assert_eq!(found.sequence(), i + 2);
            assert_eq!(back.read("count.txt"), Ok(&*i.to_string()));
        }
    }

    #[test]
    fn every_interrupted_save_leaves_a_complete_snapshot() {
        let before = sample();
        let mut after = sample();
        write(
            &mut after,
            "/notes/2026/day2.txt",
            &"long entry\n".repeat(30_000),
        );
        let mut drive = Drive::new(512);
        let mut volume = format(&mut drive, &before).unwrap();
        drive.arm(None, None);
        save(&mut drive, &mut volume, &after).unwrap();
        let (writes, flushes) = (drive.writes, drive.flushes);
        assert!(writes > 3 && flushes == 2, "{writes} {flushes}");
        let cuts = (0..writes)
            .map(|w| (Some(w), None))
            .chain((0..flushes).map(|f| (None, Some(f))));
        let keeps: [fn(usize) -> bool; 4] = [|_| false, |_| true, |i| i % 2 == 0, |i| i % 2 == 1];
        for (write_fails, flush_fails) in cuts {
            for keep in keeps {
                let mut drive = Drive::new(512);
                let mut volume = format(&mut drive, &before).unwrap();
                drive.arm(write_fails, flush_fails);
                assert!(save(&mut drive, &mut volume, &after).is_err());
                // The volume still describes the earlier snapshot.
                assert_eq!(volume.sequence(), 1);
                drive.persist(keep);
                let (mut found, back) = mounted(&mut drive);
                let expected = match found.sequence() {
                    1 => &before,
                    2 => &after,
                    n => panic!("sequence {n}"),
                };
                let cut = (write_fails, flush_fails);
                assert_eq!(contents(&back), contents(expected), "{cut:?}");
                // Only a pending header can make the new snapshot current.
                assert!(found.sequence() == 1 || cut == (None, Some(1)), "{cut:?}");
                // The next save after a failure still works.
                drive.arm(None, None);
                save(&mut drive, &mut found, &after).unwrap();
                assert_eq!(contents(&mounted(&mut drive).1), contents(&after));
            }
        }
    }

    #[test]
    fn damage_falls_back_to_the_older_snapshot() {
        let mut drive = Drive::new(512);
        let mut fs = RamFiles::default();
        write(&mut fs, "a.txt", "first");
        let mut volume = format(&mut drive, &fs).unwrap();
        write(&mut fs, "a.txt", "second");
        save(&mut drive, &mut volume, &fs).unwrap();
        assert_eq!(mounted(&mut drive).1.read("a.txt"), Ok("second"));
        let newest = volume.start(1) as usize * BLOCK + 20;
        drive.stored[newest] ^= 1;
        let (found, back) = mounted(&mut drive);
        assert_eq!((found.sequence(), back.read("a.txt")), (1, Ok("first")));
        drive.stored[newest] ^= 1;
        drive.stored[BLOCK + 17] ^= 0x40; // header 1's sequence
        assert_eq!(mounted(&mut drive).1.read("a.txt"), Ok("first"));
        drive.stored[volume.start(0) as usize * BLOCK + 9] ^= 1;
        assert_eq!(probe(&mut drive), Ok(Found::Damaged));
    }

    #[test]
    fn stale_header_cannot_authorize_overwriting_other_data() {
        let mut drive = Drive::new(512);
        let fs = sample();
        let mut volume = format(&mut drive, &fs).unwrap();
        save(&mut drive, &mut volume, &fs).unwrap();
        let original = drive.stored[..BLOCK].to_vec();
        drive.stored[..BLOCK].fill(0);
        drive.stored[510..512].copy_from_slice(&[0x55, 0xaa]);
        assert_eq!(probe(&mut drive), Ok(Found::Foreign));
        assert!(format(&mut drive, &fs).is_err());

        // Another version could have a different layout. Never replace it.
        drive.stored[..BLOCK].copy_from_slice(&original);
        drive.stored[8] += 1;
        let mut crc = Crc::new();
        crc.update(&drive.stored[..44]);
        drive.stored[44..48].copy_from_slice(&crc.value().to_le_bytes());
        assert_eq!(probe(&mut drive), Ok(Found::Foreign));

        let Seen::Valid(mut header) = classify(&original, 0, drive.blocks()) else {
            panic!("missing first header")
        };
        header.slot_blocks -= 1;
        drive.stored[..HEADER].copy_from_slice(&header.encode());
        assert_eq!(probe(&mut drive), Ok(Found::Damaged));
    }

    #[test]
    fn load_checks_the_actual_text_and_saves_never_wrap() {
        let mut drive = Drive::new(512);
        let mut fs = RamFiles::default();
        write(&mut fs, "a", "x");
        let mut volume = format(&mut drive, &fs).unwrap();
        let last = volume.start(0) as usize * BLOCK + volume.used() as usize - 1;
        assert_eq!(drive.stored[last], b'x');
        drive.stored[last] = b'y';
        assert_eq!(load(&mut drive, &volume).err(), Some(DAMAGED));
        volume.sequence = u64::MAX;
        drive.arm(None, None);
        assert_eq!(save(&mut drive, &mut volume, &fs), Err("save counter full"));
        assert_eq!((drive.writes, drive.flushes), (0, 0));
    }

    #[test]
    fn foreign_and_small_disks_are_left_alone() {
        let mut drive = Drive::new(513);
        drive.stored[3] = 1;
        assert_eq!(probe(&mut drive), Ok(Found::Foreign));
        drive.stored[3] = 0;
        // The last block of an odd-sized disk lies outside both slots.
        drive.stored[512 * BLOCK] = 7;
        assert_eq!(probe(&mut drive), Ok(Found::Unformatted));
        let fs = sample();
        let image = drive.stored.clone();
        assert_eq!(format(&mut drive, &fs), Err("the disk holds other data"));
        assert!(drive.stored == image && drive.pending.is_empty());
        let mut tiny = Drive::new(MIN_BLOCKS as usize - 1);
        assert_eq!(probe(&mut tiny), Ok(Found::TooSmall));
        assert!(format(&mut tiny, &fs).is_err());
        // A formatted disk is never formatted again.
        let mut drive = Drive::new(512);
        format(&mut drive, &fs).unwrap();
        assert!(format(&mut drive, &RamFiles::default()).is_err());
        assert_eq!(contents(&mounted(&mut drive).1), contents(&sample()));
    }

    #[test]
    fn volumes_stop_at_the_slot_limit() {
        assert_eq!(slot_blocks(MIN_BLOCKS), 127);
        assert_eq!(slot_blocks(2 + 2 * MAX_SLOT_BLOCKS), MAX_SLOT_BLOCKS);
        // 512 GB, like the Dell's SSD. The volume ends at 256 MiB + 8 KiB.
        assert_eq!(slot_blocks(1 << 27), MAX_SLOT_BLOCKS);
        let header = Header {
            slot: 0,
            sequence: 1,
            length: 4,
            slot_blocks: MAX_SLOT_BLOCKS + 1,
            crc: 0,
        };
        let mut block = [0; BLOCK];
        block[..HEADER].copy_from_slice(&header.encode());
        assert!(matches!(classify(&block, 0, u64::MAX), Seen::Damaged));
    }

    #[test]
    fn a_full_disk_refuses_the_save_and_keeps_the_last_one() {
        let mut drive = Drive::new(MIN_BLOCKS as usize);
        let mut fs = RamFiles::default();
        write(&mut fs, "a.txt", "kept");
        let mut volume = format(&mut drive, &fs).unwrap();
        let image = drive.stored.clone();
        for i in 0..2 {
            write(&mut fs, &format!("big{i}.txt"), &"x".repeat(400_000));
        }
        assert!(fs.snapshot_len() > volume.capacity());
        assert_eq!(save(&mut drive, &mut volume, &fs), Err("disk full"));
        assert!(drive.stored == image && drive.pending.is_empty());
        assert_eq!(mounted(&mut drive).1.read("a.txt"), Ok("kept"));
    }

    #[test]
    fn exhausted_memory_neither_loads_nor_writes() {
        let mut drive = Drive::new(512);
        let mut fs = RamFiles::default();
        write(&mut fs, "a.txt", &"y".repeat(5000));
        let mut volume = format(&mut drive, &fs).unwrap();
        let image = drive.stored.clone();
        {
            let _scarce = scarce::limit(4096);
            assert_eq!(probe(&mut drive), Err("out of memory"));
            assert_eq!(save(&mut drive, &mut volume, &fs), Err("out of memory"));
            assert!(load(&mut drive, &volume).is_err());
        }
        assert!(drive.stored == image && drive.pending.is_empty());
        assert_eq!(mounted(&mut drive).1.read("a.txt").map(str::len), Ok(5000));
    }
}
