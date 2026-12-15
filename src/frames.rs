//! Single-owner allocator for 4 KiB physical frames. The bitmap is dense
//! over usable runs, so a large PCI hole costs no memory. No heap needed.
pub const PAGE: u64 = 4096;
const LOW_END: u64 = 1 << 20;
const RUNS: usize = 512;
#[derive(Clone, Copy)]
struct Run {
    base: u64,
    first: usize,
    count: usize,
}
const EMPTY: Run = Run {
    base: 0,
    first: 0,
    count: 0,
};

pub struct Region {
    pub base: u64,
    pub length: u64,
    pub usable: bool,
}

pub struct Layout {
    runs: [Run; RUNS],
    len: usize,
    frames: usize,
    storage: u64,
    pages: usize,
}

impl Layout {
    /// Input must be sorted as in the boot protocol. Reserved entries may
    /// overlap each other. Reject *any* overlap with a usable entry before
    /// writing the first byte to RAM.
    pub fn plan(regions: impl IntoIterator<Item = Region>) -> Result<Self, &'static str> {
        let mut plan = Self {
            runs: [EMPTY; RUNS],
            len: 0,
            frames: 0,
            storage: 0,
            pages: 0,
        };
        let (mut prev, mut covered, mut usable_end) = (0, 0, 0);
        for Region {
            base,
            length,
            usable,
        } in regions
        {
            if length == 0 {
                continue;
            }
            let end = base.checked_add(length).ok_or("physical range overflows")?;
            if base < prev {
                return Err("unordered memory map");
            }
            if base < usable_end || (usable && base < covered) {
                return Err("usable memory overlaps another range");
            }
            prev = base;
            covered = covered.max(end);
            if !usable {
                continue;
            }
            usable_end = end;
            let start = base.max(LOW_END).div_ceil(PAGE);
            let count = (end / PAGE).saturating_sub(start);
            if count == 0 {
                continue;
            }
            let count = usize::try_from(count).map_err(|_| "range too large")?;
            let slot = plan
                .runs
                .get_mut(plan.len)
                .ok_or("too many usable ranges")?;
            *slot = Run {
                base: start * PAGE,
                first: plan.frames,
                count,
            };
            plan.frames = plan.frames.checked_add(count).ok_or("too many frames")?;
            plan.len += 1;
        }
        plan.pages = plan.frames.div_ceil(PAGE as usize * 8);
        let largest = plan.runs[..plan.len]
            .iter_mut()
            .max_by_key(|r| r.count)
            .ok_or("no usable frames above 1 MiB")?;
        if largest.count < plan.pages || plan.frames <= plan.pages {
            return Err("no space for frame bitmap");
        }
        // Carve out metadata before constructing the free list. Deleting a
        // run prefix requires renumbering all trailing runs.
        plan.storage = largest.base;
        largest.base += plan.pages as u64 * PAGE;
        largest.count -= plan.pages;
        let mut first = 0;
        for run in &mut plan.runs[..plan.len] {
            run.first = first;
            first += run.count;
        }
        plan.frames = first;
        Ok(plan)
    }
    pub fn storage(&self) -> (u64, usize) {
        (self.storage, self.pages)
    }
    pub fn highest_end(&self) -> u64 {
        let last = self.runs[self.len - 1];
        last.base + last.count as u64 * PAGE
    }
    fn address(&self, bit: usize) -> u64 {
        let runs = &self.runs[..self.len];
        let r = runs[runs.partition_point(|r| r.first <= bit) - 1];
        r.base + (bit - r.first) as u64 * PAGE
    }
    pub fn init(self, words: &mut [u64]) -> Result<Pool<'_>, &'static str> {
        let bits = words
            .get_mut(..self.frames.div_ceil(64))
            .ok_or("short frame bitmap")?;
        bits.fill(0);
        let last = self.frames % 64;
        if last != 0 {
            *bits.last_mut().unwrap() = u64::MAX << last;
        }
        Ok(Pool {
            free: self.frames,
            layout: self,
            bits,
            hint: 0,
        })
    }
}

/// Non-copyable ownership token. Dropping one reserves the frame for the
/// rest of the boot. Only release() can recycle a frame.
#[derive(Debug)]
#[must_use]
pub struct Frame {
    bit: usize,
    address: u64,
}
impl Frame {
    pub fn address(&self) -> u64 {
        self.address
    }
}

pub struct Pool<'a> {
    layout: Layout,
    bits: &'a mut [u64],
    hint: usize,
    free: usize,
}
impl Pool<'_> {
    pub fn free(&self) -> usize {
        self.free
    }
    pub fn total(&self) -> usize {
        self.layout.frames
    }
    pub fn metadata_pages(&self) -> usize {
        self.layout.pages
    }
    pub fn allocate(&mut self) -> Option<Frame> {
        if self.free == 0 {
            return None;
        }
        while self.bits[self.hint] == u64::MAX {
            self.hint += 1;
        }
        let word = &mut self.bits[self.hint];
        let offset = word.trailing_ones() as usize;
        *word |= 1 << offset;
        let bit = self.hint * 64 + offset;
        self.free -= 1;
        Some(Frame {
            bit,
            address: self.layout.address(bit),
        })
    }
    pub fn release(&mut self, frame: Frame) -> Result<(), &'static str> {
        let Frame { bit, address } = frame;
        if bit >= self.total() || self.layout.address(bit) != address {
            return Err("invalid frame");
        }
        let word = &mut self.bits[bit / 64];
        let mask = 1 << (bit % 64);
        if *word & mask == 0 {
            return Err("frame already free");
        }
        *word &= !mask;
        self.hint = self.hint.min(bit / 64);
        self.free += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ram(base: u64, length: u64) -> Region {
        Region {
            base,
            length,
            usable: true,
        }
    }
    fn hole(base: u64, length: u64) -> Region {
        Region {
            base,
            length,
            usable: false,
        }
    }
    #[test]
    fn sparse_high_memory_and_partial_pages() {
        let hi = 1 << 36;
        let map = Layout::plan([
            ram(0, LOW_END + 2 * PAGE + 1),
            hole(2 * LOW_END, 10),
            ram(hi + 1, 5 * PAGE),
        ])
        .unwrap();
        assert_eq!(map.storage(), (hi + PAGE, 1));
        let mut bits = [0; 1];
        let mut pool = map.init(&mut bits).unwrap();
        for a in [
            LOW_END,
            LOW_END + PAGE,
            hi + 2 * PAGE,
            hi + 3 * PAGE,
            hi + 4 * PAGE,
        ] {
            assert_eq!(pool.allocate().unwrap().address(), a);
        }
        assert!(pool.allocate().is_none());
    }
    #[test]
    fn exhaust_reuse_and_reject_incorrect_releases() {
        for count in [1, 2, 63, 64, 65, 127, 128, 129, 997] {
            let mut bits = [u64::MAX; 16];
            let mut p = Layout::plan([ram(LOW_END, (count + 1) * PAGE)])
                .unwrap()
                .init(&mut bits)
                .unwrap();
            let first = p.allocate().unwrap();
            for n in 2..=count {
                assert_eq!(p.allocate().unwrap().address(), LOW_END + n * PAGE);
            }
            assert_eq!(p.free(), 0);
            assert!(p.allocate().is_none());
            assert!(p.release(Frame { bit: 0, address: 0 }).is_err());
            let address = first.address();
            p.release(first).unwrap();
            assert!(p.release(Frame { bit: 0, address }).is_err());
            assert_eq!(p.allocate().unwrap().address(), address);
            assert!(p.allocate().is_none());
        }
    }
    #[test]
    fn metadata_scales_and_never_becomes_free() {
        let mut bits = [0; 1024];
        let mut p = Layout::plan([ram(LOW_END, 32769 * PAGE)])
            .unwrap()
            .init(&mut bits)
            .unwrap();
        assert_eq!((p.metadata_pages(), p.total()), (2, 32767));
        assert_eq!(p.allocate().unwrap().address(), LOW_END + 2 * PAGE);
    }
    #[test]
    fn reject_broken_maps_before_use() {
        for regions in [
            [ram(0, LOW_END * 3), hole(LOW_END, PAGE)],
            [ram(0, LOW_END * 2), ram(LOW_END, 1)],
            [hole(0, LOW_END * 2), ram(LOW_END, 1)],
            [hole(LOW_END, 1), ram(0, LOW_END)],
            [ram(0, LOW_END), ram(u64::MAX, 1)],
            [ram(0, LOW_END), ram(LOW_END, PAGE)],
        ] {
            assert!(Layout::plan(regions).is_err());
        }
        assert!(Layout::plan([hole(0, 100), hole(1, 10), ram(LOW_END, PAGE * 3)]).is_ok());
    }
}
