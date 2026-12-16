//! NVMe drives. Polled, one command at a time, with the device's interrupts
//! masked. This step drives only QEMU's emulated controller. Only the
//! RealOS data disk, which the launcher marks with its serial, may be
//! written. Every other drive is read-only: run() refuses any command but
//! identification, queue creation and reads. Every other NVMe controller,
//! including the Dell's SSD, is listed and never touched beyond reading
//! its PCI identity.
use crate::{
    hardware::{self, Serial},
    memory::Memory,
    sync::Lock,
};
use core::{
    arch::asm,
    fmt::Write,
    ptr,
    sync::atomic::{Ordering, fence},
    time::Duration,
};
use realos::{
    frames::PAGE,
    gpt::Sectors,
    nvme::{self, Completion, Queue},
    pci::{self, Address, Config, Function},
    store::{BLOCK, Disk},
};

/// QEMU's NVMe controller, Red Hat vendor ID (QEMU docs/specs/pci-ids.rst).
pub const ALLOWED: (u16, u16) = (0x1b36, 0x0010);
/// Most controllers driven: the data disk and four read-only drives.
pub const MAX_CONTROLLERS: usize = 5;
// Entries in each queue. Commands run one at a time.
const ENTRIES: u16 = 16;
// Bounce buffer pages, the most moved by one command.
const BOUNCE: usize = 16;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

// PCI configuration mechanism #1 (PCI Local Bus 3.0, section 3.2.2.3.2).
// Ring 0 on a PC. The lock keeps each address write with its data access.
// Only the storage code configures devices today. No handler does.
static CONFIG: Lock<()> = Lock::new("PCI configuration", ());
struct Ports;
fn select(at: Address, offset: u8) {
    let address = 0x8000_0000
        | u32::from(at.bus) << 16
        | u32::from(at.device) << 11
        | u32::from(at.function) << 8
        | u32::from(offset & 0xfc);
    // SAFETY: the configuration address port. No memory is accessed.
    unsafe {
        asm!("out dx, eax", in("dx") 0xcf8u16, in("eax") address, options(nomem, nostack, preserves_flags))
    }
}
impl Config for Ports {
    fn read(&mut self, at: Address, offset: u8) -> u32 {
        let _pair = CONFIG.lock();
        select(at, offset);
        let value: u32;
        // SAFETY: the configuration data port selected above.
        unsafe {
            asm!("in eax, dx", in("dx") 0xcfcu16, out("eax") value, options(nomem, nostack, preserves_flags))
        }
        value
    }
    fn write(&mut self, at: Address, offset: u8, value: u32) {
        let _pair = CONFIG.lock();
        select(at, offset);
        // SAFETY: as above. Callers write only the command register.
        unsafe {
            asm!("out dx, eax", in("dx") 0xcfcu16, in("eax") value, options(nomem, nostack, preserves_flags))
        }
    }
}

/// NVMe controllers on the PCI buses.
pub struct Search {
    /// Controllers this build may drive, in bus order.
    pub allowed: [Option<Function>; MAX_CONTROLLERS],
    /// The first controller it leaves alone, and how many there are.
    pub other: Option<Function>,
    pub others: usize,
}
pub fn search() -> Search {
    let mut found = Search {
        allowed: [None; MAX_CONTROLLERS],
        other: None,
        others: 0,
    };
    pci::scan(&mut Ports, |f| {
        if f.class != pci::NVME {
            return;
        }
        let free = found.allowed.iter_mut().find(|slot| slot.is_none());
        if let (true, Some(slot)) = ((f.vendor, f.device) == ALLOWED, free) {
            *slot = Some(f);
        } else {
            let _ = writeln!(
                Serial,
                "[disk] NVMe {:04x}:{:04x} at {} left alone",
                f.vendor, f.device, f.at
            );
            found.other = found.other.or(Some(f));
            found.others += 1;
        }
    });
    found
}

#[derive(Clone, Copy)]
struct Page {
    physical: u64,
    virt: *mut u8,
}

pub struct Controller {
    pub function: Function,
    pub identity: nvme::Controller,
    pub namespace: nvme::Namespace,
    regs: usize,
    caps: nvme::Capabilities,
    entries: u16,
    admin: Queue,
    io: Queue,
    // Admin submission, admin completion, I/O submission, I/O completion.
    queues: [Page; 4],
    bounce: [Page; BOUNCE],
    // Physical addresses of bounce pages 1 and later, for PRP lists.
    list: Page,
    pages: usize,
    stopped: Option<&'static str>,
    // The caller allows writes, if the drive is the data disk.
    may_write: bool,
    // Writes and flushes may reach the drive. Set only by reset().
    writable: bool,
}

impl Controller {
    /// Map the registers, reserve DMA pages and bring the controller up.
    /// It may write only if `may_write` and it is the RealOS data disk.
    pub fn start(
        memory: &mut Memory,
        function: Function,
        may_write: bool,
    ) -> Result<Self, &'static str> {
        if (function.vendor, function.device) != ALLOWED {
            return Err("this NVMe controller is not used yet");
        }
        let bar = pci::memory_bar(&mut Ports, function.at, 0)?;
        // CAP through the doorbells of queues 0 and 1 fit in two pages for
        // every doorbell stride checked below.
        let regs = memory.map_registers(bar, 2 * PAGE)?;
        pci::enable_dma(&mut Ports, function.at);
        let read = |offset: usize| {
            // SAFETY: an aligned register inside the uncached window.
            unsafe { ptr::with_exposed_provenance::<u32>(regs + offset).read_volatile() }
        };
        let cap = u64::from(read(nvme::CAP)) | u64::from(read(nvme::CAP + 4)) << 32;
        let caps = nvme::Capabilities::decode(cap)?;
        if caps.doorbell(1, true) + 4 > 2 * PAGE as usize {
            return Err("doorbells outside the mapped registers");
        }
        let mut page = || {
            memory
                .dma_page()
                .map(|(physical, virt)| Page { physical, virt })
                .ok_or("not enough free RAM for disk buffers")
        };
        let queues = [page()?, page()?, page()?, page()?];
        let mut bounce = [queues[0]; BOUNCE];
        for b in &mut bounce {
            *b = page()?;
        }
        let list = page()?;
        for (i, b) in bounce[1..].iter().enumerate() {
            // SAFETY: entry i of our own zeroed, page-aligned list page.
            unsafe { list.virt.cast::<u64>().add(i).write_volatile(b.physical) };
        }
        let entries = ENTRIES.min(caps.entries.min(u32::from(u16::MAX)) as u16);
        let mut c = Self {
            function,
            identity: nvme::Controller::decode(&[0; 4096]),
            namespace: nvme::Namespace {
                sectors: 0,
                sector_size: 512,
            },
            regs,
            caps,
            entries,
            admin: Queue::new(entries),
            io: Queue::new(entries),
            queues,
            bounce,
            list,
            pages: 1,
            stopped: None,
            may_write,
            writable: false,
        };
        c.reset()?;
        let _ = writeln!(
            Serial,
            "[disk] {} at {}: {} sectors of {} bytes, version {:#x}, {}",
            c.identity.model(),
            function.at,
            c.namespace.sectors,
            c.namespace.sector_size,
            c.read32(nvme::VS),
            if c.writable { "data disk" } else { "read-only" }
        );
        Ok(c)
    }

    /// Whether this is the RealOS data disk, which may be written.
    pub fn writable(&self) -> bool {
        self.writable
    }
    /// Whether the drive holds a whole number of 4 KiB blocks.
    pub fn whole_blocks(&self) -> bool {
        self.namespace.sectors.is_multiple_of(self.per_block())
    }
    fn per_block(&self) -> u64 {
        BLOCK as u64 / u64::from(self.namespace.sector_size)
    }

    fn read32(&self, offset: usize) -> u32 {
        // SAFETY: an aligned register inside the uncached window.
        unsafe { ptr::with_exposed_provenance::<u32>(self.regs + offset).read_volatile() }
    }
    fn write32(&self, offset: usize, value: u32) {
        // SAFETY: as above. Only registers this driver owns are written.
        unsafe { ptr::with_exposed_provenance_mut::<u32>(self.regs + offset).write_volatile(value) }
    }
    // Low half first, which every controller accepts (section 3.1).
    fn write64(&self, offset: usize, value: u64) {
        self.write32(offset, value as u32);
        self.write32(offset + 4, (value >> 32) as u32);
    }
    fn ready(&self, enabled: bool) -> Result<(), &'static str> {
        let limit = Duration::from_millis(self.caps.timeout_ms.into());
        let mut fatal = false;
        let done = hardware::wait(limit, || {
            let status = self.read32(nvme::CSTS);
            fatal = status == u32::MAX || (enabled && status & nvme::FATAL != 0);
            fatal || (status & nvme::READY != 0) == enabled
        });
        match (fatal, done) {
            (true, _) => Err("controller reported a fatal error"),
            (false, true) => Ok(()),
            (false, false) => Err("controller did not become ready"),
        }
    }

    /// Reset the controller and create the queues (section 7.6.1). Also
    /// restarts it after park().
    fn reset(&mut self) -> Result<(), &'static str> {
        self.stopped = Some("disk not ready");
        self.writable = false;
        let cc = self.read32(nvme::CC);
        if cc & 1 != 0 {
            self.write32(nvme::CC, cc & !1);
        }
        self.ready(false)?;
        for q in &self.queues {
            // SAFETY: our own DMA pages. The controller is disabled, so it
            // does not access them. Completion phases restart at zero.
            unsafe { q.virt.write_bytes(0, PAGE as usize) };
        }
        let n = u32::from(self.entries - 1);
        self.write32(nvme::AQA, n << 16 | n);
        self.write64(nvme::ASQ, self.queues[0].physical);
        self.write64(nvme::ACQ, self.queues[1].physical);
        (self.admin, self.io) = (Queue::new(self.entries), Queue::new(self.entries));
        fence(Ordering::SeqCst);
        self.write32(nvme::CC, nvme::ENABLE);
        self.ready(true)?;
        self.stopped = None;

        let data = [self.bounce[0].physical, 0];
        self.run(false, |id| {
            nvme::command(nvme::IDENTIFY, id, 0, data, [1, 0, 0, 0, 0, 0])
        })?;
        self.identity = nvme::Controller::decode(self.bounce_page());
        if self.identity.namespaces == 0 {
            return Err("no namespaces");
        }
        self.run(false, |id| {
            nvme::command(nvme::IDENTIFY, id, 1, data, [0; 6])
        })?;
        self.namespace = nvme::Namespace::decode(self.bounce_page())?;
        if self.namespace.sector_size as usize > BLOCK {
            return Err("unsupported sector size");
        }
        self.pages = BOUNCE.min(self.identity.max_pages.unwrap_or(u32::MAX) as usize);
        // I/O queue 1: physically contiguous, polled (sections 5.4 and 5.5).
        let size = n << 16 | 1;
        let cq = [self.queues[3].physical, 0];
        self.run(false, |id| {
            nvme::command(nvme::CREATE_CQ, id, 0, cq, [size, 1, 0, 0, 0, 0])
        })?;
        let sq = [self.queues[2].physical, 0];
        self.run(false, |id| {
            nvme::command(nvme::CREATE_SQ, id, 0, sq, [size, 1 << 16 | 1, 0, 0, 0, 0])
        })?;
        self.writable = self.may_write && self.identity.data_disk;
        Ok(())
    }

    fn bounce_page(&self) -> &[u8] {
        // SAFETY: our own DMA page. The command that filled it completed
        // and the fence in run() orders these reads after it.
        unsafe { core::slice::from_raw_parts(self.bounce[0].virt, PAGE as usize) }
    }

    // Submit one command and poll for its completion.
    fn run(&mut self, io: bool, build: impl FnOnce(u16) -> [u32; 16]) -> Result<(), &'static str> {
        if let Some(reason) = self.stopped {
            return Err(reason);
        }
        let (mut queue, qid, sq, cq) = if io {
            (self.io, 1, self.queues[2], self.queues[3])
        } else {
            (self.admin, 0, self.queues[0], self.queues[1])
        };
        let (slot, tail, id) = queue.submit();
        let entry = build(id);
        // Refused commands leave the queue copy unused and unannounced.
        nvme::permitted(io, entry[0] as u8, self.writable)?;
        // SAFETY: slot < entries, and 64-byte entries fit one page.
        let at = unsafe { sq.virt.cast::<u32>().add(usize::from(slot) * 16) };
        for (i, &dword) in entry.iter().enumerate() {
            // SAFETY: inside that entry.
            unsafe { at.add(i).write_volatile(dword) };
        }
        // The entry must be visible before the doorbell write.
        fence(Ordering::SeqCst);
        self.write32(self.caps.doorbell(qid, false), u32::from(tail));
        // SAFETY: head < entries, and 16-byte entries fit one page.
        let status = unsafe { cq.virt.cast::<u32>().add(usize::from(queue.head()) * 4 + 3) };
        // SAFETY: a DMA field the controller writes. Volatile on each poll.
        let poll = || Completion::decode(unsafe { status.read_volatile() });
        if !hardware::wait(COMMAND_TIMEOUT, || queue.is_new(poll())) {
            self.stopped = Some("the disk stopped responding");
            return Err("the disk stopped responding");
        }
        fence(Ordering::SeqCst);
        let done = poll();
        let head = queue.consume();
        self.write32(self.caps.doorbell(qid, true), u32::from(head));
        if io {
            self.io = queue;
        } else {
            self.admin = queue;
        }
        if done.id != id {
            self.stopped = Some("the disk answered out of order");
            return Err("the disk answered out of order");
        }
        if done.status != 0 {
            let _ = writeln!(
                Serial,
                "[disk] opcode {:#04x} failed with status {:#05x}",
                entry[0] as u8, done.status
            );
            return Err("the disk reported an error");
        }
        Ok(())
    }

    // Move `count` sectors between the disk and the start of the bounce
    // buffer. check() has limited them to the buffer.
    fn transfer(&mut self, write: bool, sector: u64, count: usize) -> Result<(), &'static str> {
        let bytes = count * self.namespace.sector_size as usize;
        let prp = nvme::prps(
            self.bounce[0].physical,
            self.bounce[1].physical,
            self.list.physical,
            bytes.div_ceil(PAGE as usize),
        );
        self.run(true, |id| {
            nvme::transfer(write, id, prp, sector, count as u16)
        })
    }
    // Check a request of `len` bytes from `sector`.
    fn check(&self, sector: u64, len: usize) -> Result<(), &'static str> {
        // A timed-out request may still own the DMA pages. Even preparing
        // the next write must wait until a controller reset.
        if let Some(reason) = self.stopped {
            return Err(reason);
        }
        let size = self.namespace.sector_size as usize;
        let count = (len / size) as u64;
        if !len.is_multiple_of(size)
            || sector
                .checked_add(count)
                .is_none_or(|end| end > self.namespace.sectors)
        {
            return Err("request outside the disk");
        }
        Ok(())
    }
    // The first sector of a request in whole blocks.
    fn block_sector(&self, block: u64, len: usize) -> Result<u64, &'static str> {
        let blocks = (len / BLOCK) as u64;
        if !len.is_multiple_of(BLOCK)
            || block
                .checked_add(blocks)
                .is_none_or(|end| end > self.blocks())
        {
            return Err("request outside the disk");
        }
        Ok(block * self.per_block())
    }
    // Each step fills at most the bounce buffer and respects MDTS. Steps
    // and pages hold whole sectors, which are 512 to 4,096 bytes.
    fn read_at(&mut self, sector: u64, buf: &mut [u8]) -> Result<(), &'static str> {
        self.check(sector, buf.len())?;
        let size = self.namespace.sector_size as usize;
        let step = self.pages * PAGE as usize;
        for (i, chunk) in buf.chunks_mut(step).enumerate() {
            self.transfer(false, sector + (i * step / size) as u64, chunk.len() / size)?;
            for (page, part) in self.bounce.iter().zip(chunk.chunks_mut(PAGE as usize)) {
                // SAFETY: the start of a DMA page that the completed read filled.
                unsafe { ptr::copy_nonoverlapping(page.virt, part.as_mut_ptr(), part.len()) };
            }
        }
        Ok(())
    }
    fn write_at(&mut self, sector: u64, buf: &[u8]) -> Result<(), &'static str> {
        self.check(sector, buf.len())?;
        let size = self.namespace.sector_size as usize;
        let step = self.pages * PAGE as usize;
        for (i, chunk) in buf.chunks(step).enumerate() {
            for (page, part) in self.bounce.iter().zip(chunk.chunks(PAGE as usize)) {
                // SAFETY: the start of a DMA page that no command is using.
                unsafe { ptr::copy_nonoverlapping(part.as_ptr(), page.virt, part.len()) };
            }
            self.transfer(true, sector + (i * step / size) as u64, chunk.len() / size)?;
        }
        Ok(())
    }

    /// Ask the controller to finish its work before power is removed
    /// (section 7.6.2). resume() undoes this if the power stays on.
    pub fn park(&mut self) {
        if self.stopped.is_some() {
            return;
        }
        self.write32(nvme::CC, nvme::shutdown(self.read32(nvme::CC)));
        let done = hardware::wait(SHUTDOWN_TIMEOUT, || {
            nvme::shutdown_done(self.read32(nvme::CSTS))
        });
        self.stopped = Some("the disk was stopped for power-off");
        let _ = writeln!(
            Serial,
            "[disk] shutdown {}",
            if done { "complete" } else { "timed out" }
        );
    }
    pub fn resume(&mut self) -> Result<(), &'static str> {
        self.reset().inspect_err(|&e| self.stopped = Some(e))
    }
}

/// RealOS's format, in whole 4 KiB blocks. Writes reach only the data disk.
impl Disk for Controller {
    fn blocks(&self) -> u64 {
        self.namespace.sectors / self.per_block()
    }
    fn read(&mut self, block: u64, buf: &mut [u8]) -> Result<(), &'static str> {
        let sector = self.block_sector(block, buf.len())?;
        self.read_at(sector, buf)
    }
    fn write(&mut self, block: u64, buf: &[u8]) -> Result<(), &'static str> {
        let sector = self.block_sector(block, buf.len())?;
        self.write_at(sector, buf)
    }
    fn flush(&mut self) -> Result<(), &'static str> {
        self.run(true, |id| nvme::command(nvme::FLUSH, id, 1, [0, 0], [0; 6]))
    }
}

/// Partition tables, in the drive's own sectors.
impl Sectors for Controller {
    fn sector_size(&self) -> usize {
        self.namespace.sector_size as usize
    }
    fn sectors(&self) -> u64 {
        self.namespace.sectors
    }
    fn read(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), &'static str> {
        self.read_at(lba, buf)
    }
}
