//! The NVMe data disk. Polled, one command at a time, with the device's
//! interrupts masked. This step drives only QEMU's emulated controller.
//! Every other NVMe controller, including the Dell's SSD, is listed and
//! never touched beyond reading its PCI identity.
use crate::{
    hardware::{self, HZ, Serial},
    memory::Memory,
};
use core::{
    arch::asm,
    fmt::Write,
    ptr,
    sync::atomic::{Ordering, fence},
};
use realos::{
    frames::PAGE,
    nvme::{self, Completion, Queue},
    pci::{self, Address, Config, Function},
    store::{BLOCK, Disk},
};

/// QEMU's NVMe controller, Red Hat vendor ID (QEMU docs/specs/pci-ids.rst).
pub const ALLOWED: (u16, u16) = (0x1b36, 0x0010);
// Entries in each queue. Commands run one at a time.
const ENTRIES: u16 = 16;
// Bounce buffer pages, the most moved by one command.
const BOUNCE: usize = 16;
const COMMAND_TICKS: u64 = 5 * HZ;
const SHUTDOWN_TICKS: u64 = 5 * HZ;

// PCI configuration mechanism #1 (PCI Local Bus 3.0, section 3.2.2.3.2).
// Ring 0 on a PC. Only the foreground uses ports 0xcf8 and 0xcfc.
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
        select(at, offset);
        let value: u32;
        // SAFETY: the configuration data port selected above.
        unsafe {
            asm!("in eax, dx", in("dx") 0xcfcu16, out("eax") value, options(nomem, nostack, preserves_flags))
        }
        value
    }
    fn write(&mut self, at: Address, offset: u8, value: u32) {
        select(at, offset);
        // SAFETY: as above. Callers write only the command register.
        unsafe {
            asm!("out dx, eax", in("dx") 0xcfcu16, in("eax") value, options(nomem, nostack, preserves_flags))
        }
    }
}

/// NVMe controllers on the PCI buses.
pub struct Search {
    /// The first controller this build may drive.
    pub allowed: Option<Function>,
    /// The first controller it leaves alone, and how many there are.
    pub other: Option<Function>,
    pub others: usize,
}
pub fn search() -> Search {
    let mut found = Search {
        allowed: None,
        other: None,
        others: 0,
    };
    pci::scan(&mut Ports, |f| {
        if f.class != pci::NVME {
            return;
        }
        if (f.vendor, f.device) == ALLOWED && found.allowed.is_none() {
            found.allowed = Some(f);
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
}

impl Controller {
    /// Map the registers, reserve DMA pages and bring the controller up.
    pub fn start(memory: &mut Memory, function: Function) -> Result<Self, &'static str> {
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
        };
        c.reset()?;
        let _ = writeln!(
            Serial,
            "[disk] {} at {}: {} sectors of {} bytes, version {:#x}",
            c.identity.model(),
            function.at,
            c.namespace.sectors,
            c.namespace.sector_size,
            c.read32(nvme::VS)
        );
        Ok(c)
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
        let limit = u64::from(self.caps.timeout_ms) * HZ / 1000 + 1;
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
        if !self.identity.data_disk {
            return Err("not the RealOS data disk");
        }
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
        if !self
            .namespace
            .sectors
            .is_multiple_of(BLOCK as u64 / u64::from(self.namespace.sector_size))
        {
            return Err("disk size is not a whole number of blocks");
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
        if !hardware::wait(COMMAND_TICKS, || queue.is_new(poll())) {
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

    // Move `pages` pages between the disk and the start of the bounce buffer.
    fn transfer(&mut self, write: bool, block: u64, pages: usize) -> Result<(), &'static str> {
        let per = (BLOCK / self.namespace.sector_size as usize) as u64;
        let prp = nvme::prps(
            self.bounce[0].physical,
            self.bounce[1].physical,
            self.list.physical,
            pages,
        );
        let count = (pages as u64 * per) as u16;
        self.run(true, |id| {
            nvme::transfer(write, id, prp, block * per, count)
        })
    }
    fn check(&self, block: u64, len: usize) -> Result<(), &'static str> {
        // A timed-out request may still own the DMA pages. Even preparing
        // the next write must wait until a controller reset.
        if let Some(reason) = self.stopped {
            return Err(reason);
        }
        let blocks = (len / BLOCK) as u64;
        if !len.is_multiple_of(BLOCK)
            || block
                .checked_add(blocks)
                .is_none_or(|end| end > self.blocks())
        {
            return Err("request outside the disk");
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
        let done = hardware::wait(SHUTDOWN_TICKS, || {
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

impl Disk for Controller {
    fn blocks(&self) -> u64 {
        self.namespace.sectors / (BLOCK as u64 / u64::from(self.namespace.sector_size))
    }
    fn read(&mut self, block: u64, buf: &mut [u8]) -> Result<(), &'static str> {
        self.check(block, buf.len())?;
        let step = self.pages * BLOCK;
        for (i, chunk) in buf.chunks_mut(step).enumerate() {
            let pages = chunk.len() / BLOCK;
            self.transfer(false, block + (i * self.pages) as u64, pages)?;
            for (page, part) in self.bounce.iter().zip(chunk.chunks_mut(BLOCK)) {
                // SAFETY: a whole DMA page that the completed read filled.
                unsafe { ptr::copy_nonoverlapping(page.virt, part.as_mut_ptr(), BLOCK) };
            }
        }
        Ok(())
    }
    fn write(&mut self, block: u64, buf: &[u8]) -> Result<(), &'static str> {
        self.check(block, buf.len())?;
        let step = self.pages * BLOCK;
        for (i, chunk) in buf.chunks(step).enumerate() {
            for (page, part) in self.bounce.iter().zip(chunk.chunks(BLOCK)) {
                // SAFETY: a whole DMA page that no command is using.
                unsafe { ptr::copy_nonoverlapping(part.as_ptr(), page.virt, BLOCK) };
            }
            self.transfer(true, block + (i * self.pages) as u64, chunk.len() / BLOCK)?;
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<(), &'static str> {
        self.run(true, |id| nvme::command(nvme::FLUSH, id, 1, [0, 0], [0; 6]))
    }
}
