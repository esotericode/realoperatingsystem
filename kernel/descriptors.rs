//! Intel SDM vol. 3, interrupt stack table, 64-bit TSS and system
//! descriptors. Match Limine's 64-bit selectors during the handoff.
use core::{
    arch::asm,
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

pub struct Stack {
    pub name: &'static str,
    pub bottom: u64,
    pub top: u64,
}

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

// Only the boot CPU runs. Every additional CPU would need its own TSS,
// descriptor and stacks. An I/O bitmap offset past the limit means none.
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

/// # Safety
/// Install once on the bootstrap CPU before enabling interrupt delivery.
/// The descriptors and stack tops must remain mapped for the whole boot.
pub unsafe fn install() {
    let [kernel, double, page, nmi, machine, _] = stacks();
    let mut ist = [0; 7];
    ist[..4].copy_from_slice(&[double.top, page.top, nmi.top, machine.top]);
    // In a disposable VM only, force a second page fault while the CPU
    // pushes the first fault frame. The double-fault stack must still work.
    #[cfg(feature = "fault-tests")]
    if crate::boot::option("double") {
        ist[1] = page.bottom;
    }
    let mut rsp = [0; 3];
    rsp[0] = kernel.top;
    let tss = Tss {
        reserved: 0,
        rsp,
        reserved1: 0,
        ist,
        reserved2: 0,
        reserved3: 0,
        iomap: size_of::<Tss>() as u16,
    };
    let base = (&raw const TSS) as u64;
    let limit = size_of::<Tss>() as u64 - 1;
    // Present, available 64-bit TSS. LTR sets busy before the new page
    // tables make descriptors read-only. Code/data accessed bits are preset.
    let low = limit | (base & 0xffffff) << 16 | (0x89 << 40) | ((base >> 24) & 0xff) << 56;
    let gdtr = Descriptor {
        limit: 7 * 8 - 1,
        address: (&raw const GDT) as u64,
    };
    let idtr = Descriptor {
        limit: 4095,
        address: (&raw const IDT) as u64,
    };
    // SAFETY: aligned static storage, one writer, IF clear. Reload CS via
    // far return, install the TSS before using any gates with IST set.
    unsafe {
        (&raw mut TSS).write(core::mem::MaybeUninit::new(tss));
        GDT = [
            0,
            low,
            base >> 32,
            0,
            0,
            0x00af9b000000ffff,
            0x00cf93000000ffff,
        ];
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
        IDT[255] = gate(spurious, 0);
        asm!(
            "lgdt [{gdt}]", "push 0x28", "lea rax, [rip + 2f]", "push rax", "retfq",
            "2:", "mov ax, 0x30", "mov ds, ax", "mov es, ax", "mov ss, ax",
            "mov fs, ax", "mov gs, ax", "mov ax, 0x08", "ltr ax", "lidt [{idt}]",
            gdt = in(reg) &gdtr, idt = in(reg) &idtr, out("rax") _,
        );
    }
}
