//! Limine base revision 4. All responses remain reserved throughout this boot.
//! https://github.com/limine-bootloader/limine-protocol/blob/trunk/PROTOCOL.md
use limine::{
    BaseRevision,
    firmware_type::FirmwareType,
    framebuffer::Framebuffer,
    memory_map::{Entry, EntryType},
    mp::RequestFlags,
    request::{
        FirmwareTypeRequest, FramebufferRequest, HhdmRequest, MemoryMapRequest, MpRequest,
        RequestsEndMarker, RequestsStartMarker, RsdpRequest,
    },
    response::MpResponse,
};

#[used]
#[unsafe(link_section = ".requests_start")]
static START: RequestsStartMarker = RequestsStartMarker::new();
#[used]
#[unsafe(link_section = ".requests")]
static REVISION: BaseRevision = BaseRevision::with_revision(4);
#[used]
#[unsafe(link_section = ".requests")]
static DISPLAY: FramebufferRequest = FramebufferRequest::new();
#[used]
#[unsafe(link_section = ".requests")]
static MEMORY: MemoryMapRequest = MemoryMapRequest::new();
#[used]
#[unsafe(link_section = ".requests")]
static IMAGE: limine::request::ExecutableAddressRequest =
    limine::request::ExecutableAddressRequest::new();
#[used]
#[unsafe(link_section = ".requests")]
static FIRMWARE: FirmwareTypeRequest = FirmwareTypeRequest::new();
#[used]
#[unsafe(link_section = ".requests")]
static HHDM: HhdmRequest = HhdmRequest::new();
#[used]
#[unsafe(link_section = ".requests")]
static RSDP: RsdpRequest = RsdpRequest::new();
#[used]
#[unsafe(link_section = ".requests")]
static CMD: limine::request::ExecutableCmdlineRequest =
    limine::request::ExecutableCmdlineRequest::new();
// Limine starts every other CPU and parks it until RealOS releases it.
// Ask for x2APIC where Limine allows it. Without this flag Limine must
// switch firmware's x2APIC back to xAPIC, and it refuses to boot where
// x2APIC is locked on. RealOS drives both modes.
#[used]
#[unsafe(link_section = ".requests")]
static MP: MpRequest = MpRequest::new().with_flags(RequestFlags::X2APIC);
#[used]
#[unsafe(link_section = ".requests_end")]
static END: RequestsEndMarker = RequestsEndMarker::new();

pub fn framebuffer() -> Framebuffer<'static> {
    assert!(REVISION.is_supported(), "unsupported boot protocol");
    DISPLAY
        .get_response()
        .and_then(|r| r.framebuffers().next())
        .expect("missing framebuffer")
}

pub fn image() -> (u64, u64) {
    let response = IMAGE.get_response().expect("missing executable address");
    (response.virtual_base(), response.physical_base())
}

pub fn direct_map() -> u64 {
    let base = HHDM.get_response().expect("missing direct map").offset();
    assert!(base >= 0xffff_8000_0000_0000 && base.is_multiple_of(4096));
    base
}
pub fn rsdp_physical() -> Option<u64> {
    (RSDP.get_response()?.address() as u64).checked_sub(direct_map())
}

// SAFETY: limine 0.5 declares EntryType as a transparent u64. Type 8
// (reserved but mapped) was added in protocol revision 4.
pub const RESERVED_MAPPED: EntryType = unsafe { core::mem::transmute::<u64, EntryType>(8) };

pub fn map() -> &'static [&'static Entry] {
    MEMORY.get_response().expect("missing memory map").entries()
}

pub fn usable_bytes() -> u64 {
    map()
        .iter()
        .filter(|e| e.entry_type == EntryType::USABLE)
        .map(|e| e.length)
        .sum()
}

/// The CPUs Limine started and parked, including the boot CPU.
pub fn processors() -> Option<&'static MpResponse> {
    MP.get_response()
}

pub fn firmware() -> &'static str {
    match FIRMWARE.get_response().map(|r| r.firmware_type()) {
        Some(FirmwareType::UEFI_64) => "64-bit UEFI",
        Some(FirmwareType::UEFI_32) => "32-bit UEFI",
        Some(FirmwareType::X86_BIOS) => "BIOS",
        _ => "unknown firmware",
    }
}

// These checkpoints execute in order on the boot processor. The only
// shared mutable state is an index. Faults can read it without taking a lock.
use core::{
    fmt::Write,
    sync::atomic::{AtomicUsize, Ordering},
};
#[repr(usize)]
pub enum Stage {
    Entry,
    Display,
    Processor,
    Memory,
    Platform,
    Paging,
    Heap,
    Release,
    Clock,
    Console,
    Interrupts,
    Keyboard,
    Timer,
    Processors,
    Threads,
    Storage,
    Shell,
}
const STAGES: [&str; 17] = [
    "Kernel entry",
    "Framebuffer setup",
    "Processor check",
    "Boot memory map",
    "ACPI discovery",
    "Kernel page tables",
    "Kernel heap",
    "Processor release",
    "Clock calibration",
    "Console setup",
    "Interrupt routing",
    "i8042 keyboard setup",
    "Timer setup",
    "Processor startup",
    "Thread scheduler",
    "Data disk",
    "Interactive shell",
];
static PHASE: AtomicUsize = AtomicUsize::new(Stage::Entry as usize);
pub fn enter(stage: Stage) {
    PHASE.store(stage as usize, Ordering::Release);
    let _ = writeln!(crate::hardware::Serial, "[boot] {}", current());
}
pub fn current() -> &'static str {
    STAGES[PHASE.load(Ordering::Acquire)]
}
pub fn stages() -> &'static [&'static str] {
    &STAGES[..=PHASE.load(Ordering::Acquire)]
}
/// The framebuffer was validated, so a fatal error can use it.
pub fn has_video() -> bool {
    PHASE.load(Ordering::Acquire) > Stage::Display as usize
}

pub fn build_id() -> u64 {
    unsafe extern "C" {
        static build_id: [u8; 8];
    }
    // SAFETY: link.ld checks the GNU note size and points at its digest.
    // Read the first eight bytes in file order from the read-only segment.
    u64::from_be_bytes(unsafe { build_id })
}

pub fn arguments() -> &'static str {
    CMD.get_response()
        .and_then(|r| r.cmdline().to_str().ok())
        .unwrap_or("")
}
pub fn option(value: &str) -> bool {
    arguments().split_ascii_whitespace().any(|arg| arg == value)
}
