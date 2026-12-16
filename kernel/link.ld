OUTPUT_FORMAT(elf64-x86-64)
ENTRY(_start)
PHDRS {
    requests PT_LOAD FLAGS(6);
    text PT_LOAD FLAGS(5);
    rodata PT_LOAD FLAGS(4);
    data PT_LOAD FLAGS(6);
}
SECTIONS {
    . = 0xffffffff80000000;
    image_base = .;
    .requests : ALIGN(4096) {
        KEEP(*(.requests_start))
        KEEP(*(.requests))
        KEEP(*(.requests_end))
    } :requests
    .text : ALIGN(4096) { *(.text .text.*) } :text
    text_start = ADDR(.text);
    .rodata : ALIGN(4096) { *(.rodata .rodata.*) } :rodata
    rodata_start = ADDR(.rodata);
    .note.gnu.build-id : ALIGN(4) {
        KEEP(*(.note.gnu.build-id))
    } :rodata
    ASSERT(SIZEOF(.note.gnu.build-id) == 36, "expected a 20-byte GNU build ID")
    build_id = ADDR(.note.gnu.build-id) + 16;
    .data : ALIGN(4096) { *(.data .data.* .got .got.*) } :data
    data_start = ADDR(.data);
    .bss : ALIGN(4096) { *(.bss .bss.* COMMON) } :data
    .cpu_tables (NOLOAD) : ALIGN(4096) {
        tables_start = .;
        KEEP(*(.cpu_tables))
        . = ALIGN(4096);
    } :data
    /* Reserve the stacks in the image. RealOS omits all guard pages from
       its page tables and never creates direct-map aliases for this image.
       The boot CPU owns the first five. Only the CPU elected to report a
       crash enters the last. */
    .stacks (NOLOAD) : ALIGN(4096) {
        stacks_start = .;
        . += 4096;
        kernel_bottom = .; . += 512K; kernel_top = .;
        . += 4096;
        double_bottom = .; . += 32K; double_top = .;
        . += 4096;
        page_bottom = .; . += 32K; page_top = .;
        . += 4096;
        nmi_bottom = .; . += 32K; nmi_top = .;
        . += 4096;
        machine_bottom = .; . += 32K; machine_top = .;
        . += 4096;
        emergency_bottom = .; . += 32K; emergency_stack_top = .;
        . += 4096;
        image_end = .;
    } :data
    ASSERT(image_end <= 0xffffffffc0000000, "kernel overlaps device window")
    /DISCARD/ : { *(.eh_frame* .note.* .comment) }
}
