//! Bookkeeping for the kernel heap: a first-fit bitmap over 16-byte
//! granules, the same idea as the frame allocator at a finer grain.
//! Offsets are relative to the arena base, which the kernel aligns to
//! MAX_ALIGN. Nothing here touches the memory it describes, so every
//! invariant runs in host tests. Callers pass each block's original size
//! back on release, as Rust's GlobalAlloc does, so blocks need no headers.

pub const GRANULE: usize = 16;
/// Largest alignment the arena can honor. The kernel's base is page aligned.
pub const MAX_ALIGN: usize = 4096;

/// Bitmap words needed to track an arena of `bytes`.
pub const fn words(bytes: usize) -> usize {
    (bytes / GRANULE).div_ceil(64)
}

fn granules(size: usize) -> usize {
    size.max(1).div_ceil(GRANULE)
}

/// One bit per granule, set while allocated. Bits past the last granule
/// stay set so that no search can return them.
pub struct Arena<'a> {
    bits: &'a mut [u64],
    granules: usize,
    // No word below `hint` has a free granule.
    hint: usize,
    used: usize,
}

impl<'a> Arena<'a> {
    /// Track `bytes` of arena, rounded down to whole granules. Overwrites
    /// the bitmap, so every granule starts free.
    pub fn new(bits: &'a mut [u64], bytes: usize) -> Result<Self, &'static str> {
        let granules = bytes / GRANULE;
        let bits = bits
            .get_mut(..granules.div_ceil(64))
            .ok_or("short heap bitmap")?;
        bits.fill(0);
        if !granules.is_multiple_of(64) {
            *bits.last_mut().unwrap() = u64::MAX << (granules % 64);
        }
        Ok(Self {
            bits,
            granules,
            hint: 0,
            used: 0,
        })
    }
    pub fn size(&self) -> usize {
        self.granules * GRANULE
    }
    pub fn used(&self) -> usize {
        self.used * GRANULE
    }

    // First granule in lo..hi whose bit equals `value`.
    fn find(&self, lo: usize, hi: usize, value: bool) -> Option<usize> {
        let mut i = lo;
        while i < hi {
            let word = self.bits[i / 64];
            let word = if value { word } else { !word };
            let rest = word >> (i % 64);
            if rest != 0 {
                let found = i + rest.trailing_zeros() as usize;
                return (found < hi).then_some(found);
            }
            i = (i / 64 + 1) * 64;
        }
        None
    }
    fn fill(&mut self, lo: usize, hi: usize, value: bool) {
        let mut i = lo;
        while i < hi {
            let end = ((i / 64 + 1) * 64).min(hi);
            let width = end - i;
            let mask = if width == 64 {
                u64::MAX
            } else {
                ((1 << width) - 1) << (i % 64)
            };
            if value {
                self.bits[i / 64] |= mask;
            } else {
                self.bits[i / 64] &= !mask;
            }
            i = end;
        }
    }
    // Granule range of a block that lies inside the arena.
    fn block(&self, offset: usize, size: usize) -> Option<(usize, usize)> {
        let lo = offset / GRANULE;
        let hi = lo.checked_add(granules(size))?;
        (offset.is_multiple_of(GRANULE) && hi <= self.granules).then_some((lo, hi))
    }

    /// Offset of a new block of at least `size` bytes, or None when no free
    /// run fits. `align` must be a power of two up to MAX_ALIGN.
    pub fn allocate(&mut self, size: usize, align: usize) -> Option<usize> {
        if !align.is_power_of_two() || align > MAX_ALIGN {
            return None;
        }
        let n = granules(size);
        let step = (align / GRANULE).max(1);
        let mut start = self
            .find(self.hint * 64, self.granules, false)?
            .next_multiple_of(step);
        loop {
            let end = start.checked_add(n).filter(|&end| end <= self.granules)?;
            let Some(taken) = self.find(start, end, true) else {
                break;
            };
            // Skip the whole allocated run, not one granule at a time.
            start = self
                .find(taken, self.granules, false)?
                .next_multiple_of(step);
        }
        self.fill(start, start + n, true);
        self.used += n;
        while self.bits.get(self.hint) == Some(&u64::MAX) {
            self.hint += 1;
        }
        Some(start * GRANULE)
    }

    /// Free a block. An error means the caller's bookkeeping is corrupt;
    /// the arena is left unchanged.
    pub fn release(&mut self, offset: usize, size: usize) -> Result<(), &'static str> {
        let (lo, hi) = self
            .block(offset, size)
            .ok_or("heap block outside the arena")?;
        if self.find(lo, hi, false).is_some() {
            return Err("heap block is not allocated");
        }
        self.fill(lo, hi, false);
        self.used -= hi - lo;
        self.hint = self.hint.min(lo / 64);
        Ok(())
    }

    /// Grow or shrink an allocated block without moving it. False means the
    /// block is unchanged and the caller must move the data instead.
    pub fn resize(&mut self, offset: usize, old: usize, new: usize) -> bool {
        let Some((lo, hi)) = self.block(offset, old) else {
            return false;
        };
        if self.find(lo, hi, false).is_some() {
            return false;
        }
        let Some(end) = lo.checked_add(granules(new)) else {
            return false;
        };
        if end > hi {
            if end > self.granules || self.find(hi, end, true).is_some() {
                return false;
            }
            self.fill(hi, end, true);
            self.used += end - hi;
        } else if end < hi {
            self.fill(end, hi, false);
            self.used -= hi - end;
            self.hint = self.hint.min(end / 64);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::{vec, vec::Vec};

    fn arena(bits: &mut Vec<u64>, bytes: usize) -> Arena<'_> {
        *bits = vec![0x5a5a_5a5a_5a5a_5a5a; words(bytes)];
        Arena::new(bits, bytes).unwrap()
    }

    #[test]
    fn alignment_is_honored_and_bounded() {
        let mut bits = Vec::new();
        let mut a = arena(&mut bits, 64 * 1024);
        assert_eq!(a.allocate(1, 1), Some(0));
        for align in [16, 32, 64, 256, 4096] {
            let offset = a.allocate(24, align).unwrap();
            assert!(offset.is_multiple_of(align), "{offset:#x} {align}");
        }
        assert_eq!(a.allocate(16, 8192), None);
        assert_eq!(a.allocate(16, 48), None);
        // Six blocks, 1 + 2 * 5 granules. Alignment gaps stay free.
        assert_eq!(a.used(), 11 * GRANULE);
        assert_eq!(a.allocate(16, 16), Some(3 * GRANULE));
    }

    #[test]
    fn exhaustion_and_reuse() {
        let mut bits = Vec::new();
        // 100 granules: the last word is partly outside the arena.
        let mut a = arena(&mut bits, 100 * GRANULE + 7);
        assert_eq!(a.size(), 100 * GRANULE);
        let blocks: Vec<_> = (0..10).map(|_| a.allocate(150, 16).unwrap()).collect();
        assert_eq!(a.used(), a.size());
        assert_eq!(a.allocate(1, 16), None);
        a.release(blocks[3], 150).unwrap();
        assert_eq!(a.allocate(161, 16), None);
        assert_eq!(a.allocate(160, 16), Some(blocks[3]));
        // Neighbors coalesce without any merge step.
        a.release(blocks[8], 150).unwrap();
        a.release(blocks[9], 150).unwrap();
        assert_eq!(a.allocate(320, 16), Some(blocks[8]));
        assert_eq!(a.allocate(0, 1), None);
        assert_eq!(Arena::new(&mut [], 0).unwrap().allocate(1, 1), None);
        assert!(Arena::new(&mut [0], 65 * GRANULE).is_err());
    }

    #[test]
    fn release_rejects_foreign_blocks() {
        let mut bits = Vec::new();
        let mut a = arena(&mut bits, 4096);
        let x = a.allocate(32, 16).unwrap();
        assert_eq!(a.release(x + 8, 16), Err("heap block outside the arena"));
        assert_eq!(a.release(4096, 16), Err("heap block outside the arena"));
        assert_eq!(
            a.release(usize::MAX - 15, 16),
            Err("heap block outside the arena")
        );
        assert_eq!(a.release(x, 48), Err("heap block is not allocated"));
        assert_eq!(a.used(), 32);
        a.release(x, 32).unwrap();
        assert_eq!(a.release(x, 32), Err("heap block is not allocated"));
        assert_eq!(a.used(), 0);
    }

    #[test]
    fn resize_in_place() {
        let mut bits = Vec::new();
        let mut a = arena(&mut bits, 4096);
        let x = a.allocate(32, 16).unwrap();
        let y = a.allocate(32, 16).unwrap();
        // Blocked by y, then free to grow once y is gone.
        assert!(!a.resize(x, 32, 33));
        assert!(a.resize(x, 32, 20));
        assert_eq!(a.used(), 64);
        a.release(y, 32).unwrap();
        assert!(a.resize(x, 32, 1000));
        assert_eq!(a.used(), 1008);
        assert!(!a.resize(x, 1000, 4097));
        // Shrinking frees the tail for others.
        assert!(a.resize(x, 1000, 16));
        assert_eq!(a.allocate(16, 16), Some(16));
        assert!(!a.resize(x + 16 * 8, 16, 32), "unallocated block grew");
        assert!(!a.resize(4096, 16, 32));
        assert_eq!(a.used(), 32);
    }

    // Random operations against a simple model of live blocks.
    #[test]
    fn random_operations_never_overlap() {
        let mut bits = Vec::new();
        let mut a = arena(&mut bits, 37 * 64 * GRANULE + 5 * GRANULE);
        let mut live: Vec<(usize, usize)> = Vec::new();
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n) as usize
        };
        for _ in 0..20_000 {
            match next(3) {
                0 => {
                    let size = 1 + next(700);
                    let align = 1 << next(9);
                    if let Some(offset) = a.allocate(size, align) {
                        assert!(offset.is_multiple_of(align));
                        assert!(offset + size <= a.size());
                        live.push((offset, size));
                    }
                }
                1 if !live.is_empty() => {
                    let (offset, size) = live.swap_remove(next(live.len() as u64));
                    a.release(offset, size).unwrap();
                }
                _ if !live.is_empty() => {
                    let i = next(live.len() as u64);
                    let new = 1 + next(900);
                    if a.resize(live[i].0, live[i].1, new) {
                        live[i].1 = new;
                    }
                }
                _ => {}
            }
            let mut sorted = live.clone();
            sorted.sort();
            for pair in sorted.windows(2) {
                let end = pair[0].0 + granules(pair[0].1) * GRANULE;
                assert!(end <= pair[1].0, "{pair:?}");
            }
            let used: usize = live.iter().map(|&(_, s)| granules(s) * GRANULE).sum();
            assert_eq!(a.used(), used);
        }
    }
}
