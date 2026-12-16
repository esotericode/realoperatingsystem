// Start on kernel-owned memory while Limine's mappings are still live.
// The new address space preserves this stack at the same virtual address.
// GS holds the boot CPU's block (kernel/cpus.rs) before any Rust runs.
.global _start
_start:
    cli
    cld
    lea rsp, [rip + kernel_top]
    lea rax, [rip + BOOT_CPU]
    mov rdx, rax
    shr rdx, 32
    mov ecx, 0xc0000101
    wrmsr
    xor ebp, ebp
    call kmain
    ud2

// x86_64-unknown-none has no red zone and emits no SIMD or FP.
// Save caller-saved registers before entering the SysV Rust handler.
.macro irq name target
.global \name
\name:
    push rax
    push rcx
    push rdx
    push rsi
    push rdi
    push r8
    push r9
    push r10
    push r11
    push rbx
    mov rbx, rsp
    and rsp, -16
    cld
    call \target
    mov rsp, rbx
    pop rbx
    pop r11
    pop r10
    pop r9
    pop r8
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop rax
    iretq
.endm

irq irq0 timer_interrupt
irq irq1 keyboard_interrupt
irq local_timer local_timer_interrupt
irq wake wake_interrupt

// Intel SDM vol. 3, Interrupt and Exception Handling. Supply a zero
// placeholder when the CPU did not push an error code. All stubs are
// terminal. No hardware or software interrupt is routed to vectors 0..31.
.macro exception n
fault_\n:
    .if (\n != 8) && (\n != 10) && (\n != 11) && (\n != 12) && (\n != 13) && (\n != 14) && (\n != 17) && (\n != 21) && (\n != 29) && (\n != 30)
    push 0
    .endif
    push \n
    jmp capture
    .pushsection .rodata
    .quad fault_\n
    .popsection
.endm

.pushsection .rodata
.balign 8
.global exception_stubs
exception_stubs:
.popsection
.irp i,0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    exception \i
.endr

.global fault
fault:
    push 0
    push 256
capture:
    cli
    cld
    // Match crash::Frame. Read CR2 before the first call. Keep the saved
    // frame on the CPU entry stack (IST for critical faults) and reserve
    // a separate stack for the Rust reporter.
    push rbp
    push rdx
    push rcx
    push rbx
    push rax
    mov rax, cr2
    push rax
    // Elect on the entry stack, below the frame, because only one CPU may
    // use the reporter stack. RBX is callee-saved and already in the frame.
    mov rbx, rsp
    and rsp, -16
    call elect_reporter
    test al, al
    jz 1f
    mov rdi, rbx
    lea rsp, [rip + emergency_stack_top]
    call fatal_exception
    ud2
1:
    call stop_cpu
    ud2

.global spurious
spurious:
    iretq
