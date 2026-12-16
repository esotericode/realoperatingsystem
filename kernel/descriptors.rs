//! Intel SDM vol. 3, interrupt stack table, 64-bit TSS and system
//! descriptors. Match Limine's 64-bit selectors during the handoff.
//! Each CPU has its own GDT and TSS. All share one IDT, written once by
//! the boot CPU before any other starts.
use core::{
    arch::asm,
    cell::UnsafeCell,
    mem::{offset_of, size_of},
};

#[repr(C, packed)]
struct Descriptor {
    limit: u16,
    address: u64,
}

unsafe extern "C" {
    fn irq0();
    fn irq1();
    fn local_timer();
    fn fault();
    static exception_stubs: [unsafe extern "C" fn(); 32];
    fn spurious();
    fn wake();
}

unsafe extern "C" {
    static kernel_bottom: u8;
    static kernel_top: u8;
    static double_bottom: u8;
    static double_top: u8;
    static page_bottom: u8;
    static page_top: u8;
    static nmi_bottom: u8;
    static nmi_top: u8;
    static machine_bottom: u8;
    static machine_top: u8;
    static emergency_bottom: u8;
    static emergency_stack_top: u8;
}

#[derive(Clone, Copy)]
pub struct Stack {
    pub name: &'static str,
    pub bottom: u64,
    pub top: u64,
}

impl Stack {
    pub const NONE: Stack = Stack {
        name: "",
        bottom: 0,
        top: 0,
    };
}

/// Every CPU's own stacks in TSS order: the kernel stack, then IST 1 to 4.
pub const NAMES: [&str; 5] = [
    "Kernel",
    "Double fault",
    "Page fault",
    "NMI",
    "Machine check",
];

pub fn stacks() -> [Stack; 6] {
    macro_rules! stack {
        ($name:literal, $bottom:ident, $top:ident) => {
            Stack {
                name: $name,
                bottom: (&raw const $bottom) as u64,
                top: (&raw const $top) as u64,
            }
        };
    }
    [
        stack!("Kernel", kernel_bottom, kernel_top),
        stack!("Double fault", double_bottom, double_top),
        stack!("Page fault", page_bottom, page_top),
        stack!("NMI", nmi_bottom, nmi_top),
        stack!("Machine check", machine_bottom, machine_top),
        stack!("Reporter", emergency_bottom, emergency_stack_top),
    ]
}

// An I/O bitmap offset past the limit means none.
#[repr(C, packed)]
struct Tss {
    reserved: u32,
    rsp: [u64; 3],
    reserved1: u64,
    ist: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    iomap: u16,
}
const _: () = {
    assert!(size_of::<Tss>() == 104);
    assert!(offset_of!(Tss, ist) == 36);
    assert!(offset_of!(Tss, iomap) == 102);
};

impl Tss {
    const EMPTY: Tss = Tss {
        reserved: 0,
        rsp: [0; 3],
        reserved1: 0,
        ist: [0; 7],
        reserved2: 0,
        reserved3: 0,
        iomap: size_of::<Tss>() as u16,
    };

    /// Ring 0 enters on the kernel stack. Double faults, page faults,
    /// NMIs and machine checks enter on IST 1 to 4.
    fn new(stacks: &[Stack; 5]) -> Tss {
        let mut ist = [0; 7];
        for (slot, stack) in ist.iter_mut().zip(&stacks[1..]) {
            *slot = stack.top;
        }
        Tss {
            rsp: [stacks[0].top, 0, 0],
            ist,
            ..Tss::EMPTY
        }
    }
}

/// A null entry, a 64-bit TSS descriptor at 0x08, two unused entries
/// and Limine's 64-bit code and data selectors, 0x28 and 0x30. LTR sets
/// the busy bit, so the GDT must be writable then. Code/data accessed
/// bits are preset.
fn gdt(tss: u64) -> [u64; 7] {
    let limit = size_of::<Tss>() as u64 - 1;
    // Present, available 64-bit TSS.
    let low = limit | (tss & 0xffffff) << 16 | (0x89 << 40) | ((tss >> 24) & 0xff) << 56;
    [
        0,
        low,
        tss >> 32,
        0,
        0,
        0x00af9b000000ffff,
        0x00cf93000000ffff,
    ]
}

/// Another CPU's GDT and TSS, kept in its per-CPU block on the heap. The
/// CPU writes the busy bit into the GDT when it loads its task register.
#[repr(C, align(16))]
pub struct Tables {
    gdt: UnsafeCell<[u64; 7]>,
    tss: Tss,
}

impl Tables {
    pub const fn empty() -> Tables {
        Tables {
            gdt: UnsafeCell::new([0; 7]),
            tss: Tss::EMPTY,
        }
    }

    /// Describe `stacks`. Call at the tables' final address, before the
    /// CPU that will load them starts.
    pub fn prepare(&mut self, stacks: &[Stack; 5]) {
        self.tss = Tss::new(stacks);
        let tss = (&raw const self.tss) as u64;
        *self.gdt.get_mut() = gdt(tss);
    }
}

#[unsafe(link_section = ".cpu_tables")]
static mut TSS: core::mem::MaybeUninit<Tss> = core::mem::MaybeUninit::uninit();
#[unsafe(link_section = ".cpu_tables")]
static mut GDT: [u64; 7] = [0; 7];
#[unsafe(link_section = ".cpu_tables")]
static mut IDT: [u128; 256] = [0; 256];

fn gate(handler: unsafe extern "C" fn(), ist: u8) -> u128 {
    let ptr = handler as usize as u128;
    (ptr & 0xffff) | (0x28 << 16) | ((ist as u128) << 32) | (0x8e << 40) | ((ptr & !0xffff) << 32)
}

/// Load a GDT, reload every segment, load the task register at 0x08 and
/// the shared IDT.
///
/// # Safety
/// Interrupts masked. `gdt` and the TSS it names stay mapped and in
/// place for the rest of the boot, and the TSS is available. The shared
/// IDT is complete.
unsafe fn load(gdt: *const [u64; 7]) {
    let gdtr = Descriptor {
        limit: 7 * 8 - 1,
        address: gdt as u64,
    };
    let idtr = Descriptor {
        limit: 4095,
        address: (&raw const IDT) as u64,
    };
    // SAFETY: as the caller promises. Reload CS via far return.
    unsafe {
        asm!(
            "lgdt [{gdt}]", "push 0x28", "lea rax, [rip + 2f]", "push rax", "retfq",
            "2:", "mov ax, 0x30", "mov ds, ax", "mov es, ax", "mov ss, ax",
            "mov fs, ax", "mov ax, 0x08", "ltr ax", "lidt [{idt}]",
            gdt = in(reg) &gdtr, idt = in(reg) &idtr, out("rax") _,
        );
    }
}

/// Load another CPU's GDT, TSS and the shared IDT. GS keeps its base.
///
/// # Safety
/// On the CPU that owns `tables`, once, with interrupts masked, after
/// the boot CPU ran `install` and `Tables::prepare`.
pub unsafe fn load_cpu(tables: &Tables) {
    // SAFETY: the per-CPU block is never freed. No other CPU loads it.
    unsafe { load(tables.gdt.get()) }
}

/// # Safety
/// Install once on the bootstrap CPU before enabling interrupt delivery.
/// The descriptors and stack tops must remain mapped for the whole boot.
/// GS already holds the boot CPU's block, which `load` leaves alone.
pub unsafe fn install() {
    let [kernel, double, page, nmi, machine, _] = stacks();
    let own = [kernel, double, page, nmi, machine];
    // In a disposable VM only, force a second page fault while the CPU
    // pushes the first fault frame. The double-fault stack must still work.
    #[cfg(feature = "fault-tests")]
    let own = {
        let mut own = own;
        if crate::boot::option("double") {
            own[2].top = own[2].bottom;
        }
        own
    };
    let tss = Tss::new(&own);
    // SAFETY: aligned static storage, one writer, IF clear. LTR sets
    // busy before the new page tables make descriptors read-only. Install
    // the TSS before using any gates with IST set.
    unsafe {
        (&raw mut TSS).write(core::mem::MaybeUninit::new(tss));
        GDT = gdt((&raw const TSS) as u64);
        IDT = [gate(fault, 0); 256];
        for (i, &entry) in exception_stubs.iter().enumerate() {
            let index = match i {
                8 => 1,
                14 => 2,
                2 => 3,
                18 => 4,
                _ => 0,
            };
            IDT[i] = gate(entry, index);
        }
        IDT[32] = gate(irq0, 0);
        IDT[33] = gate(irq1, 0);
        IDT[39] = gate(spurious, 0);
        IDT[crate::apic::TIMER_VECTOR as usize] = gate(local_timer, 0);
        IDT[crate::apic::WAKE_VECTOR as usize] = gate(wake, 0);
        IDT[255] = gate(spurious, 0);
        load(&raw const GDT);
    }
}
