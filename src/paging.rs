//! Four-level x86-64 kernel mappings. Intel SDM vol. 3, chapter 4.
//! No user mappings, no replacement of a present leaf, no RWX permission.
//! Page tables live for the entire boot, even on partial setup failure.
//! Removing a mapping clears its 4 KiB leaves. The caller invalidates
//! every TLB that may hold them.
use crate::frames::PAGE;
pub const LARGE: u64 = PAGE * 512;
const PRESENT: u64 = 1;
const WRITE: u64 = 1 << 1;
const PWT: u64 = 1 << 3;
const PCD: u64 = 1 << 4;
const HUGE: u64 = 1 << 7; // PAT bit on 4 KiB leaves
const NX: u64 = 1 << 63;
const ADDRESS: u64 = 0x000f_ffff_ffff_f000;
const HIGH: u64 = 0xffff_8000_0000_0000;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Kind {
    Code,
    ReadOnly,
    Data,
    Framebuffer,
    Device,
}
impl Kind {
    fn flags(self) -> u64 {
        // Limine x86 PAT indices 0 (WB), 3 (UC), 5 (WC). Use 4 KiB
        // mappings for devices so the PAT selector always lives at bit 7.
        PRESENT
            | match self {
                Self::Code => 0,
                Self::ReadOnly => NX,
                Self::Data => WRITE | NX,
                Self::Framebuffer => WRITE | NX | PWT | (1 << 7),
                Self::Device => WRITE | NX | PWT | PCD,
            }
    }
}

pub trait Store {
    /// Return a fresh zeroed page, permanently reserved for this tree.
    fn allocate(&mut self) -> Option<u64>;
    fn read(&self, page: u64, index: usize) -> u64;
    fn write(&mut self, page: u64, index: usize, value: u64);
}

type Result<T> = core::result::Result<T, &'static str>;

pub struct Root {
    address: u64,
    pages: usize,
    limit: u64,
}

fn index(va: u64, shift: u32) -> usize {
    ((va >> shift) & 511) as usize
}

// The last-level table and index of a present 4 KiB leaf.
fn leaf(store: &impl Store, root: u64, va: u64) -> Option<(u64, usize)> {
    let mut table = root;
    for shift in [39, 30, 21] {
        let entry = store.read(table, index(va, shift));
        if entry & (PRESENT | HUGE) != PRESENT {
            return None;
        }
        table = entry & ADDRESS;
    }
    let i = index(va, 12);
    (store.read(table, i) & PRESENT != 0).then_some((table, i))
}

impl Root {
    pub fn new(store: &mut impl Store, physical_bits: u32) -> Result<Self> {
        if !(32..=52).contains(&physical_bits) {
            return Err("bad CPU physical address width");
        }
        let mut root = Self {
            address: 0,
            pages: 0,
            limit: 1 << physical_bits,
        };
        root.address = root.table(store)?;
        Ok(root)
    }
    fn table(&mut self, store: &mut impl Store) -> Result<u64> {
        let page = store.allocate().ok_or("out of page-table frames")?;
        if page == 0 || page >= self.limit || !page.is_multiple_of(PAGE) {
            return Err("invalid page-table frame");
        }
        self.pages += 1;
        Ok(page)
    }
    pub fn address(&self) -> u64 {
        self.address
    }
    pub fn pages(&self) -> usize {
        self.pages
    }

    /// Map page-aligned half-open ranges. Only plain RAM gets large pages.
    /// On error, discard the unfinished tree or leave the new range unused.
    pub fn map(
        &mut self,
        store: &mut impl Store,
        mut va: u64,
        mut pa: u64,
        len: u64,
        kind: Kind,
    ) -> Result<()> {
        if va < HIGH
            || len == 0
            || !(va | pa | len).is_multiple_of(PAGE)
            || va.checked_add(len).is_none()
            || pa.checked_add(len).is_none_or(|end| end > self.limit)
        {
            return Err("invalid page range");
        }
        let end = va + len;
        while va < end {
            let large = matches!(kind, Kind::Data | Kind::ReadOnly)
                && (va | pa).is_multiple_of(LARGE)
                && end - va >= LARGE;
            let mut table = self.address;
            for shift in [39, 30, 21, 12] {
                let i = index(va, shift);
                let entry = store.read(table, i);
                if shift == 12 || (large && shift == 21) {
                    if entry != 0 {
                        return Err("overlapping virtual mappings");
                    }
                    store.write(table, i, pa | kind.flags() | if large { HUGE } else { 0 });
                    break;
                }
                table = if entry == 0 {
                    let next = self.table(store)?;
                    store.write(table, i, next | PRESENT | WRITE);
                    next
                } else if entry & (PRESENT | HUGE) == PRESENT {
                    entry & ADDRESS
                } else {
                    return Err("mapping collides with large page");
                };
            }
            let size = if large { LARGE } else { PAGE };
            pa += size;
            va += size;
        }
        Ok(())
    }

    /// Remove a page-aligned range of 4 KiB mappings, all present, or
    /// change nothing. Large pages are never split. Tables stay in place.
    pub fn unmap(&mut self, store: &mut impl Store, va: u64, len: u64) -> Result<()> {
        if va < HIGH
            || len == 0
            || !(va | len).is_multiple_of(PAGE)
            || va.checked_add(len).is_none()
        {
            return Err("invalid page range");
        }
        let pages = (va..va + len).step_by(PAGE as usize);
        if pages
            .clone()
            .any(|page| leaf(store, self.address, page).is_none())
        {
            return Err("range not mapped with 4 KiB pages");
        }
        for page in pages {
            let (table, i) =
                leaf(store, self.address, page).ok_or("range changed while unmapping")?;
            store.write(table, i, 0);
        }
        Ok(())
    }

    /// The physical address `va` maps to, if any.
    pub fn translate(&self, store: &impl Store, va: u64) -> Option<u64> {
        let mut table = self.address;
        for shift in [39, 30, 21, 12] {
            let entry = store.read(table, index(va, shift));
            if entry & PRESENT == 0 {
                return None;
            }
            if shift == 12 || (shift == 21 && entry & HUGE != 0) {
                let mask = (1u64 << shift) - 1;
                return Some((entry & ADDRESS & !mask) | (va & mask));
            }
            table = entry & ADDRESS;
        }
        None
    }

    /// Compare physical address and permissions, tolerating hardware-set
    /// accessed and dirty bits. All intermediate entries must be supervisor RW.
    pub fn matches(&self, store: &impl Store, va: u64, expected: Option<(u64, Kind)>) -> bool {
        let mut table = self.address;
        for shift in [39, 30, 21, 12] {
            let entry = store.read(table, index(va, shift));
            if entry == 0 {
                return expected.is_none();
            }
            let clean = entry & !((1 << 5) | (1 << 6));
            if shift == 12 || (shift == 21 && entry & HUGE != 0) {
                let Some((pa, kind)) = expected else {
                    return false;
                };
                let mask = (1u64 << shift) - 1;
                let size_bit = if shift == 21 { HUGE } else { 0 };
                return va & mask == pa & mask && clean == (pa & !mask) | kind.flags() | size_bit;
            }
            if clean & !ADDRESS != PRESENT | WRITE {
                return false;
            }
            table = clean & ADDRESS;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    #[derive(Default)]
    struct Ram(Vec<[u64; 512]>);
    impl Store for Ram {
        fn allocate(&mut self) -> Option<u64> {
            if self.0.len() >= 16 {
                return None;
            }
            self.0.push([0; 512]);
            Some(self.0.len() as u64 * PAGE)
        }
        fn read(&self, p: u64, i: usize) -> u64 {
            self.0[p as usize / 4096 - 1][i]
        }
        fn write(&mut self, p: u64, i: usize, value: u64) {
            self.0[p as usize / 4096 - 1][i] = value;
        }
    }
    #[test]
    fn permissions_and_holes() {
        let mut s = Ram::default();
        let mut tree = Root::new(&mut s, 48).unwrap();
        for (i, k) in [
            Kind::Code,
            Kind::ReadOnly,
            Kind::Data,
            Kind::Framebuffer,
            Kind::Device,
        ]
        .into_iter()
        .enumerate()
        {
            let p = (i as u64 + 1) * PAGE * 2;
            tree.map(&mut s, HIGH + p, p, PAGE, k).unwrap();
            assert!(tree.matches(&s, HIGH + p + 123, Some((p + 123, k))));
            assert!(tree.matches(&s, HIGH + p - 1, None));
            assert!(tree.matches(&s, HIGH + p + PAGE, None));
            let flags = s.0[3][(p / PAGE) as usize] & !ADDRESS;
            assert_eq!(flags, [1, NX | 1, NX | 3, NX | 0x8b, NX | 0x1b][i]);
            assert!(tree.map(&mut s, HIGH + p, p, PAGE, Kind::Data).is_err());
        }
        s.0[0][256] |= 4;
        assert!(!tree.matches(&s, HIGH + 2 * PAGE, Some((2 * PAGE, Kind::Code))));
    }
    #[test]
    fn high_ram_with_large_pages_and_unaligned_edges() {
        let mut s = Ram::default();
        let mut t = Root::new(&mut s, 42).unwrap();
        let p = 1u64 << 36;
        t.map(
            &mut s,
            HIGH + p - PAGE,
            p - PAGE,
            LARGE + 2 * PAGE,
            Kind::Data,
        )
        .unwrap();
        for offset in [p - PAGE, p, p + 31337, p + LARGE - 1, p + LARGE] {
            assert!(t.matches(&s, HIGH + offset, Some((offset, Kind::Data))));
        }
        assert!(t.matches(&s, HIGH + p + LARGE + PAGE, None));
        assert!(t.map(&mut s, HIGH + p + PAGE, p, PAGE, Kind::Code).is_err());
        assert!(
            t.map(&mut s, HIGH + p + LARGE, p, LARGE, Kind::Data)
                .is_err()
        );
    }
    #[test]
    fn reject_overflows_low_mappings_and_exhaustion() {
        let mut s = Ram::default();
        let mut t = Root::new(&mut s, 36).unwrap();
        for (v, p, n) in [
            (0, 0, PAGE),
            (HIGH - 1, 0, PAGE),
            (HIGH, 0, 0),
            (HIGH, 1, PAGE),
            (HIGH, 0, 1),
            (HIGH, 1 << 36, PAGE),
            (u64::MAX - PAGE + 1, 0, PAGE),
            (HIGH, u64::MAX - PAGE + 1, PAGE),
        ] {
            assert!(t.map(&mut s, v, p, n, Kind::Data).is_err());
        }
        assert_eq!(t.pages(), 1);
        for i in 0..5 {
            t.map(&mut s, HIGH + (i << 39), 0, PAGE, Kind::ReadOnly)
                .unwrap();
        }
        assert!(
            t.map(&mut s, HIGH + (5 << 39), 0, PAGE, Kind::Data)
                .is_err()
        );
        assert!(t.matches(&s, HIGH, Some((0, Kind::ReadOnly))));
    }
    #[test]
    fn unmap_clears_whole_ranges_of_small_pages_only() {
        let mut s = Ram::default();
        let mut t = Root::new(&mut s, 42).unwrap();
        let base = HIGH + (1 << 30);
        t.map(&mut s, base, 0x5000, 3 * PAGE, Kind::Data).unwrap();
        t.map(&mut s, base + LARGE, LARGE, LARGE, Kind::Data)
            .unwrap();
        let tables = t.pages();
        // Nothing changes when part of the range is absent or large.
        for (va, len) in [
            (base, 4 * PAGE),
            (base - PAGE, 2 * PAGE),
            (base + LARGE, PAGE),
            (base + 1, PAGE),
            (base, 0),
            (0, PAGE),
        ] {
            assert!(t.unmap(&mut s, va, len).is_err());
        }
        assert!(t.matches(&s, base, Some((0x5000, Kind::Data))));
        assert!(t.matches(&s, base + LARGE, Some((LARGE, Kind::Data))));
        t.unmap(&mut s, base + PAGE, PAGE).unwrap();
        assert!(t.matches(&s, base, Some((0x5000, Kind::Data))));
        assert!(t.matches(&s, base + PAGE, None));
        assert!(t.matches(&s, base + 2 * PAGE, Some((0x7000, Kind::Data))));
        assert!(t.unmap(&mut s, base + PAGE, PAGE).is_err());
        // The hole can be mapped again, read-only this time.
        t.map(&mut s, base + PAGE, 0x9000, PAGE, Kind::ReadOnly)
            .unwrap();
        assert!(t.matches(&s, base + PAGE, Some((0x9000, Kind::ReadOnly))));
        assert_eq!(t.pages(), tables, "tables are kept, not replaced");
        assert_eq!(t.translate(&s, base + 2 * PAGE + 9), Some(0x7009));
        assert_eq!(
            t.translate(&s, base + LARGE + 0x12345),
            Some(LARGE + 0x12345)
        );
        assert_eq!(t.translate(&s, base - PAGE), None);
        assert_eq!(t.translate(&s, 0), None);
    }
}
