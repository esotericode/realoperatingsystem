//! NVM Express 1.4 structures and queue bookkeeping. kernel/disk.rs makes
//! the register and memory accesses. Section and figure numbers refer to
//! the NVM Express Base Specification, revision 1.4c.
type Result<T> = core::result::Result<T, &'static str>;

/// Controller registers (section 3.1).
pub const CAP: usize = 0x00;
pub const VS: usize = 0x08;
pub const CC: usize = 0x14;
pub const CSTS: usize = 0x1c;
pub const AQA: usize = 0x24;
pub const ASQ: usize = 0x28;
pub const ACQ: usize = 0x30;
const DOORBELLS: usize = 0x1000;

/// Controller status bits.
pub const READY: u32 = 1;
pub const FATAL: u32 = 1 << 1;
const SHUTDOWN_STATUS: u32 = 3 << 2;
const SHUTDOWN_DONE: u32 = 2 << 2;

/// Admin and NVM command opcodes (figures 139 and 346).
pub const CREATE_SQ: u8 = 0x01;
pub const CREATE_CQ: u8 = 0x05;
pub const IDENTIFY: u8 = 0x06;
pub const FLUSH: u8 = 0x00;
pub const WRITE: u8 = 0x01;
pub const READ: u8 = 0x02;

/// Whether the driver may submit a command. This is the one place that
/// enforces a read-only drive: it may be identified, given its I/O queues
/// and read. Only a writable drive may also take Write and Flush.
pub fn permitted(io: bool, opcode: u8, writable: bool) -> Result<()> {
    match (io, opcode) {
        (false, IDENTIFY | CREATE_CQ | CREATE_SQ) | (true, READ) => Ok(()),
        (true, WRITE | FLUSH) if writable => Ok(()),
        (true, WRITE | FLUSH) => Err("the drive is read-only"),
        _ => Err("NVMe command not allowed"),
    }
}

/// The fields of CAP that RealOS depends on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    /// Most entries in one queue.
    pub entries: u32,
    /// Worst case for the ready bit to follow the enable bit.
    pub timeout_ms: u32,
    /// Bytes between doorbells.
    pub stride: usize,
}
impl Capabilities {
    pub fn decode(cap: u64) -> Result<Self> {
        let field = |shift: u32, bits: u32| (cap >> shift) & ((1 << bits) - 1);
        // Only the NVM command set and 4 KiB memory pages are supported.
        if field(37, 8) & 1 == 0 {
            return Err("NVM command set not supported");
        }
        if field(48, 4) != 0 {
            return Err("4 KiB pages not supported");
        }
        Ok(Self {
            entries: field(0, 16) as u32 + 1,
            timeout_ms: (field(24, 8) as u32).max(1) * 500,
            stride: 4 << field(32, 4),
        })
    }
    /// Offset of a queue's tail (submission) or head (completion) doorbell.
    pub fn doorbell(&self, queue: u16, completion: bool) -> usize {
        DOORBELLS + (2 * usize::from(queue) + usize::from(completion)) * self.stride
    }
}

/// Enable with 64-byte submission and 16-byte completion entries, 4 KiB
/// pages, the NVM command set and round-robin arbitration (figure 78).
pub const ENABLE: u32 = (4 << 20) | (6 << 16) | 1;
/// Request a normal shutdown (CC.SHN = 01b).
pub fn shutdown(cc: u32) -> u32 {
    (cc & !(3 << 14)) | (1 << 14)
}
pub fn shutdown_done(csts: u32) -> bool {
    csts & SHUTDOWN_STATUS == SHUTDOWN_DONE
}

/// A submission queue entry (figure 104).
pub fn command(opcode: u8, id: u16, namespace: u32, prp: [u64; 2], cdw: [u32; 6]) -> [u32; 16] {
    let mut c = [0; 16];
    c[0] = u32::from(opcode) | u32::from(id) << 16;
    c[1] = namespace;
    c[6] = prp[0] as u32;
    c[7] = (prp[0] >> 32) as u32;
    c[8] = prp[1] as u32;
    c[9] = (prp[1] >> 32) as u32;
    c[10..].copy_from_slice(&cdw);
    c
}
/// Read or write `count` sectors from `sector` (figures 372 and 388).
pub fn transfer(write: bool, id: u16, prp: [u64; 2], sector: u64, count: u16) -> [u32; 16] {
    let cdw = [
        sector as u32,
        (sector >> 32) as u32,
        u32::from(count - 1),
        0,
        0,
        0,
    ];
    command(if write { WRITE } else { READ }, id, 1, prp, cdw)
}

/// A completion queue entry (figure 124).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Completion {
    pub id: u16,
    pub phase: bool,
    /// Status code type and status code. Zero is success.
    pub status: u16,
}
impl Completion {
    pub fn decode(dw3: u32) -> Self {
        Self {
            id: dw3 as u16,
            phase: dw3 & (1 << 16) != 0,
            status: (dw3 >> 17) as u16 & 0x7ff,
        }
    }
}

/// A submission queue and its completion queue, each `size` entries,
/// running one command at a time. The controller marks each new
/// completion with the current phase, which flips on every wrap.
#[derive(Clone, Copy, Debug)]
pub struct Queue {
    size: u16,
    tail: u16,
    head: u16,
    phase: bool,
    id: u16,
}
impl Queue {
    pub fn new(size: u16) -> Self {
        assert!(size >= 2);
        Self {
            size,
            tail: 0,
            head: 0,
            phase: true,
            id: 0,
        }
    }
    /// The entry for the next command, its new tail for the doorbell and
    /// its command identifier.
    pub fn submit(&mut self) -> (u16, u16, u16) {
        let slot = self.tail;
        self.tail = (self.tail + 1) % self.size;
        self.id = self.id.wrapping_add(1);
        (slot, self.tail, self.id)
    }
    /// The completion entry to poll.
    pub fn head(&self) -> u16 {
        self.head
    }
    /// Whether the polled entry was written since the last wrap.
    pub fn is_new(&self, c: Completion) -> bool {
        c.phase == self.phase
    }
    /// Consume the polled entry. Returns the new head for the doorbell.
    pub fn consume(&mut self) -> u16 {
        self.head = (self.head + 1) % self.size;
        if self.head == 0 {
            self.phase = !self.phase;
        }
        self.head
    }
}

/// From Identify Controller (figure 247).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Controller {
    pub model: [u8; 40],
    /// Only the data device created by the RealOS launcher opts in.
    pub data_disk: bool,
    /// Most 4 KiB pages in one transfer, if limited.
    pub max_pages: Option<u32>,
    pub namespaces: u32,
}
impl Controller {
    pub fn decode(data: &[u8]) -> Self {
        let mut model = [0; 40];
        model.copy_from_slice(&data[24..64]);
        Self {
            model,
            data_disk: &data[4..24] == b"realos-data         ",
            max_pages: match data[77] {
                0 => None,
                n => Some(1u32.checked_shl(u32::from(n)).unwrap_or(u32::MAX)),
            },
            namespaces: u32::from_le_bytes(data[516..520].try_into().unwrap()),
        }
    }
    /// The model number without padding, or "NVMe" if it is not ASCII.
    pub fn model(&self) -> &str {
        let text = core::str::from_utf8(&self.model)
            .ok()
            .filter(|s| s.bytes().all(|b| (32..=126).contains(&b)))
            .map(str::trim);
        text.filter(|s| !s.is_empty()).unwrap_or("NVMe")
    }
}

/// From Identify Namespace (figure 245).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Namespace {
    pub sectors: u64,
    pub sector_size: u32,
}
impl Namespace {
    pub fn decode(data: &[u8]) -> Result<Self> {
        let sectors = u64::from_le_bytes(data[..8].try_into().unwrap());
        let format = usize::from(data[26] & 0xf);
        if format > usize::from(data[25]) {
            return Err("invalid sector format");
        }
        let lbaf = u32::from_le_bytes(data[128 + 4 * format..][..4].try_into().unwrap());
        if lbaf & 0xffff != 0 {
            return Err("sectors carry metadata");
        }
        let shift = (lbaf >> 16) & 0xff;
        if !(9..=12).contains(&shift) {
            return Err("unsupported sector size");
        }
        if sectors == 0 {
            return Err("empty namespace");
        }
        Ok(Self {
            sectors,
            sector_size: 1 << shift,
        })
    }
}

/// PRP entries for `pages` pages of a bounce buffer whose list page holds
/// the physical addresses of its second and later pages (section 4.3).
pub fn prps(first: u64, second: u64, list: u64, pages: usize) -> [u64; 2] {
    match pages {
        1 => [first, 0],
        2 => [first, second],
        _ => [first, list],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_follow_cap_fields() {
        // QEMU 11: MQES 2047, TO 15 (7.5 s), DSTRD 0, CSS NVM, MPSMIN 0.
        let qemu = 0x0040_0020_0f01_07ff;
        let caps = Capabilities::decode(qemu).unwrap();
        assert_eq!(
            (caps.entries, caps.timeout_ms, caps.stride),
            (2048, 7500, 4)
        );
        assert_eq!(caps.doorbell(0, false), 0x1000);
        assert_eq!(caps.doorbell(1, true), 0x100c);
        let wide = Capabilities::decode(qemu | 2 << 32).unwrap();
        assert_eq!(wide.doorbell(1, false), 0x1020);
        assert!(Capabilities::decode(qemu & !(1 << 37)).is_err());
        assert!(Capabilities::decode(qemu | 1 << 48).is_err());
    }

    #[test]
    fn commands_and_completions_match_the_layouts() {
        let c = transfer(true, 7, [0x1234_5000, 0x9_0000_1000], 0x1_0000_0002, 8);
        assert_eq!(
            c,
            [
                0x7_0001,
                1,
                0,
                0,
                0,
                0,
                0x1234_5000,
                0,
                0x1000,
                9,
                2,
                1,
                7,
                0,
                0,
                0
            ]
        );
        let done = Completion::decode(0x0001_0007);
        assert_eq!((done.id, done.phase, done.status), (7, true, 0));
        // Invalid field (SCT 0, SC 2) with phase clear.
        let failed = Completion::decode(0x0004_0003);
        assert_eq!((failed.id, failed.phase, failed.status), (3, false, 2));
        assert_eq!(shutdown(0x46_0001 | 3 << 14), 0x46_4001);
        assert!(shutdown_done(0x9) && !shutdown_done(0x5));
    }

    #[test]
    fn read_only_drives_take_only_identification_queues_and_reads() {
        for writable in [false, true] {
            for io in [false, true] {
                for opcode in 0..=u8::MAX {
                    let expected = match (io, opcode) {
                        (false, 0x01 | 0x05 | 0x06) | (true, 0x02) => Ok(()),
                        (true, 0x00 | 0x01) if writable => Ok(()),
                        (true, 0x00 | 0x01) => Err("the drive is read-only"),
                        _ => Err("NVMe command not allowed"),
                    };
                    assert_eq!(
                        permitted(io, opcode, writable),
                        expected,
                        "{io} {opcode:#x}"
                    );
                }
            }
        }
    }

    #[test]
    fn queues_flip_phase_on_every_wrap() {
        let mut q = Queue::new(3);
        let mut ids = [0; 7];
        for (i, id) in ids.iter_mut().enumerate() {
            let (slot, tail, cid) = q.submit();
            assert_eq!((slot, tail), (i as u16 % 3, (i as u16 + 1) % 3));
            *id = cid;
            let phase = (i / 3) % 2 == 0;
            assert_eq!(q.head(), i as u16 % 3);
            assert!(q.is_new(Completion::decode(u32::from(phase) << 16)));
            assert!(!q.is_new(Completion::decode(u32::from(!phase) << 16)));
            assert_eq!(q.consume(), (i as u16 + 1) % 3);
        }
        assert_eq!(ids, [1, 2, 3, 4, 5, 6, 7]);
    }

    #[test]
    fn identify_data_gives_model_limits_and_sector_size() {
        let mut data = [0; 4096];
        data[24..64].copy_from_slice(b"QEMU NVMe Ctrl                          ");
        data[77] = 7;
        data[516] = 1;
        let ctrl = Controller::decode(&data);
        assert!(!ctrl.data_disk);
        data[4..24].copy_from_slice(b"realos-data         ");
        assert!(Controller::decode(&data).data_disk);
        data[15] = b'2';
        assert!(!Controller::decode(&data).data_disk);
        assert_eq!(
            (ctrl.model(), ctrl.max_pages, ctrl.namespaces),
            ("QEMU NVMe Ctrl", Some(128), 1)
        );
        data[24] = 0xff;
        assert_eq!(Controller::decode(&data).model(), "NVMe");
        data[77] = 0;
        assert_eq!(Controller::decode(&data).max_pages, None);

        let mut ns = [0; 4096];
        ns[..8].copy_from_slice(&131_072u64.to_le_bytes());
        ns[25] = 1; // two formats
        ns[26] = 1; // using the second
        ns[128..132].copy_from_slice(&(9u32 << 16).to_le_bytes());
        ns[132..136].copy_from_slice(&(12u32 << 16).to_le_bytes());
        assert_eq!(
            Namespace::decode(&ns),
            Ok(Namespace {
                sectors: 131_072,
                sector_size: 4096
            })
        );
        ns[26] = 2;
        assert_eq!(Namespace::decode(&ns), Err("invalid sector format"));
        ns[26] = 0;
        ns[128] = 8;
        assert_eq!(Namespace::decode(&ns), Err("sectors carry metadata"));
        ns[128] = 0;
        ns[130] = 13;
        assert_eq!(Namespace::decode(&ns), Err("unsupported sector size"));
        assert_eq!(prps(0x1000, 0x5000, 0x9000, 1), [0x1000, 0]);
        assert_eq!(prps(0x1000, 0x5000, 0x9000, 2), [0x1000, 0x5000]);
        assert_eq!(prps(0x1000, 0x5000, 0x9000, 16), [0x1000, 0x9000]);
    }
}
