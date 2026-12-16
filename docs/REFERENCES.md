# RealOS technical references

## Toolchain and specifications

The first working build used stable Rust and Cargo 1.100.1, Limine 12.11.3,
QEMU 11.1.4, Fedora's edk2-ovmf 20261117-3.fc45 and mtools 4.0.50.
Check the pinned Rust version in [rust-toolchain.toml](../rust-toolchain.toml),
dependency versions in [Cargo.lock](../Cargo.lock) and the bootloader digest
in [Makefile](../Makefile). The first build's versions are historical.
When changing tools, record the versions tested and any reason to keep
an older dependency.

- [Rust's bare-metal x86-64 target](https://doc.rust-lang.org/rustc/platform-support/x86_64-unknown-none.html)
  describes the calling convention used by the interrupt stubs. Recheck
  register preservation if we enable floating point or SIMD.
- [Limine release](https://github.com/limine-bootloader/limine/releases/tag/v12.11.3),
  [configuration](https://github.com/limine-bootloader/limine/blob/v12.11.3/CONFIG.md)
  and [protocol](https://github.com/limine-bootloader/limine-protocol/blob/trunk/PROTOCOL.md)
  cover image layout, request delimiters, base revision 4, x86-64 entry state,
  the framebuffer, memory map, higher-half direct map and RSDP. Revision 4
  maps ACPI tables and returns a virtual RSDP address. The x86 caching
  section assigns PAT index 3 to uncached memory. The Rust binding is a separate package.
  Its [0.6.5 source](https://docs.rs/crate/limine/0.6.5/source/src/lib.rs)
  enables the nightly-only ptr_metadata feature. Keep 0.5.0 while using this
  stable compiler and revisit both the binding and interrupt handoff together.
- [ACPI 6.6](https://uefi.org/sites/default/files/resources/ACPI_Spec_6.6.pdf),
  sections 5.2.5 through 5.2.12, describes the RSDP, table headers, root
  directories, FADT boot flags and MADT. See the Interrupt Source Override
  section for ISA polarity and trigger flags.
- [Intel software developer manuals](https://www.intel.com/content/www/us/en/developer/articles/technical/intel-sdm.html),
  volume 3, cover four-level paging, PAT, local APIC and x2APIC registers.
  Compare [I/O APIC redirection](https://wiki.osdev.org/IOAPIC) and the
  [local APIC register map](https://wiki.osdev.org/APIC) with `kernel/apic.rs`.
- The OSDev references for [PIC initialization](https://wiki.osdev.org/8259_PIC),
  [PIT channel 0](https://wiki.osdev.org/Programmable_Interval_Timer),
  [i8042 controller configuration](https://wiki.osdev.org/I8042_PS/2_Controller)
  and [keyboard scan code set 1](https://wiki.osdev.org/PS/2_Keyboard#Scan_Code_Set_1)
  describe the PC assumptions to check again for physical hardware.
- [QEMU releases](https://www.qemu.org/download/) and
  [QMP commands](https://www.qemu.org/docs/master/interop/qemu-qmp-ref.html)
  cover the emulator and the send-key and screendump calls in the test runner.
- [Noto Sans Mono](https://github.com/google/fonts/tree/main/ofl/notosansmono)
  supplies the console glyphs through [noto-sans-mono-bitmap](https://docs.rs/noto-sans-mono-bitmap/0.4.0/).
  Third-party notices for Rust dependencies and the font live under
  `licenses/`. The image also includes the Limine license and third-party
  notices extracted from the verified archive.

## Kernel heap

The allocator implements Rust's
[`GlobalAlloc`](https://doc.rust-lang.org/core/alloc/trait.GlobalAlloc.html)
contract. Allocation failure in infallible collections goes through
[`handle_alloc_error`](https://doc.rust-lang.org/alloc/alloc/fn.handle_alloc_error.html),
which panics in `no_std` builds. The editor uses
[`Vec::try_reserve_exact`](https://doc.rust-lang.org/alloc/vec/struct.Vec.html#method.try_reserve_exact)
instead. Intel SDM volume 3, section 4.10.4.3, states that changing a
paging-structure entry from not present to present needs no invalidation.

## Restart

[ACPI 6.6](https://uefi.org/specs/ACPI/6.6/04_ACPI_Hardware_Specification.html)
section 4.8.3.6 defines the 8-bit reset register. Section 5.2.9 gives
the FADT layout: flags at offset 112 (Table 5.10, `RESET_REG_SUP` is bit 10),
`RESET_REG` at 116 and `RESET_VALUE` at 128. Section 5.2.3.2 describes the
Generic Address Structure and its address space IDs. Compare the method
order and delays with [Linux v6.18 x86 reboot.c](https://github.com/torvalds/linux/blob/v6.18/arch/x86/kernel/reboot.c),
[ACPI reboot.c](https://github.com/torvalds/linux/blob/v6.18/drivers/acpi/reboot.c)
and ACPICA's `acpi_reset` in [hwxface.c](https://github.com/torvalds/linux/blob/v6.18/drivers/acpi/acpica/hwxface.c).
Linux checks only the revision and flag, and ACPICA writes 8 bits to an
I/O register whatever width the FADT gives. RealOS uses its own code.

## Power off

[ACPI 6.6](https://uefi.org/specs/ACPI/6.6/04_ACPI_Hardware_Specification.html)
sections 4.8.3.1.1 and 4.8.3.2.1 list the PM1 status and control bits
(`SCI_EN` 0, `SLP_TYP` 10–12, `SLP_EN` 13, `WAK_STS` 15). Section 4.8.2.5
polls `SCI_EN` after a mode change. Table 5.9 in section 5.2.9 places
`SMI_CMD` at FADT offset 48, `ACPI_ENABLE` at 52, the 32-bit PM1 event and
control blocks at 56 to 68, their lengths at 88 and 89, `X_DSDT` at 140 and
the 64-bit PM1 blocks at 148 to 184. `HW_REDUCED_ACPI` is flag bit 20.
[Section 7.4.2.6](https://uefi.org/specs/ACPI/6.6/07_Power_and_Performance_Mgmt.html)
and Table 7.11 define `\_S5`. [Sections 16.1.7, 16.3.1 and 16.3.4](https://uefi.org/specs/ACPI/6.6/16_Waking_and_Sleeping.html)
cover soft off and switching between legacy and ACPI mode.
[Chapter 20](https://uefi.org/specs/ACPI/6.6/20_AML_Specification.html)
encodes AML. See 20.2.3 for integer constants, 20.2.4 for PkgLength and
20.2.5.1 and 20.2.5.4 for `Name` and `Package`. Compare the register writes
with ACPICA's `acpi_hw_legacy_sleep` in [hwesleep.c](https://github.com/torvalds/linux/blob/v6.18/drivers/acpi/acpica/hwesleep.c)
and address selection in [tbfadt.c](https://github.com/torvalds/linux/blob/v6.18/drivers/acpi/acpica/tbfadt.c).

The AML reader follows [section 5.3](https://uefi.org/specs/ACPI/6.6/05_ACPI_Software_Programming_Model.html)
for name search and 20.2.5 for the term and operand encodings.
`AcpiPsGetNextNamepath` in ACPICA's [psargs.c](https://github.com/acpica/acpica/blob/version-20240827/source/components/parser/psargs.c)
decides which names are calls. [linuxhw/ACPI](https://github.com/linuxhw/ACPI/tree/d6d30c6ef6f45506567f25a302c64f009d8f5f4e/Notebook/Dell/Latitude)
publishes `acpidump` output from Latitude laptops. Its `.bin` files hold
each table as hex. To replay a table, save its raw bytes, for example with
`sudo cat /sys/firmware/acpi/tables/DSDT > dsdt.dat` on Linux, then run
`REALOS_DSDT=dsdt.dat cargo test --lib aml::tests::replay -- --ignored --nocapture`.
Keep firmware dumps in the ignored `raw/` folder, never in Git.

## Processor startup and timekeeping

These references cover the [boot clock](DESIGN.md#clock) and [processor startup](ROADMAP.md#v030-time-and-multiple-cores).

- The Limine protocol specifies where [response structures live](https://github.com/limine-bootloader/limine-protocol/blob/877c2d4c50e170575f8b8e7fbf7b8fa89b1dc157/PROTOCOL.md#L102-L103)
  and how to [release a parked processor](https://github.com/limine-bootloader/limine-protocol/blob/877c2d4c50e170575f8b8e7fbf7b8fa89b1dc157/PROTOCOL.md#mp-multiprocessor-feature).
  Compare the required write to `goto_address` with the read-only loader
  mappings in [the current kernel](../kernel/memory/paging.rs).
  Use the [module response](https://github.com/limine-bootloader/limine-protocol/blob/877c2d4c50e170575f8b8e7fbf7b8fa89b1dc157/PROTOCOL.md#module-feature)
  to locate programs and preserve their storage through the handoff.
- Limine 12.11.3's `smp.c` starts each CPU with INIT, a 10 ms stall and
  two startup IPIs, then waits up to a second for it. Its trampoline's
  `parking64` loop waits in MWAIT when CPUID.01H:ECX[3] reports MONITOR,
  and otherwise spins with PAUSE. On release it loads the record's stack
  and calls the entry with the record in RDI. With the x2APIC request
  flag it enables x2APIC unless the DMAR table opts out. Without the flag
  it returns firmware's x2APIC to xAPIC and stops if x2APIC is locked.
- Intel SDM volume 3 covers the MP initialization protocol, the interrupt
  command register in xAPIC and x2APIC modes and the delivery status bit.
  It also notes that a software-disabled local APIC can still send IPIs.
  RealOS rejects broadcast addresses and avoids destination shorthands.
  See [volume 3A, section 12.6.1](https://cdrdv2-public.intel.com/835754/253668-sdm-vol-3a.pdf#page=411)
  for pending commands, [12.12.3](https://cdrdv2-public.intel.com/835754/253668-sdm-vol-3a.pdf#page=432)
  for store ordering before an x2APIC WRMSR and [12.12.9](https://cdrdv2-public.intel.com/835754/253668-sdm-vol-3a.pdf#page=436)
  for broadcast. Compare [Linux v6.18's physical IPI path](https://github.com/torvalds/linux/blob/v6.18/arch/x86/kernel/apic/x2apic_phys.c#L40-L47).
- RealOS requests Limine base revision 4. The [x86-64 entry state](https://github.com/limine-bootloader/limine-protocol/blob/877c2d4c50e170575f8b8e7fbf7b8fa89b1dc157/PROTOCOL.md#L461-L470)
  only guarantees that the remaining CR4 bits are clear from revision 5.
  Every CPU flushes global translations when it switches page tables.
- Linux v6.18 `check_tsc_warp` in
  [tsc_sync.c](https://github.com/torvalds/linux/blob/v6.18/arch/x86/kernel/tsc_sync.c)
  has CPUs take turns under a lock comparing serialized TSC readings for
  20 ms. RealOS's [clock agreement](DESIGN.md#clock-agreement) check
  follows it.
- QEMU 11.1.4's `query-cpu-model-expansion` reports `monitor` false for
  `max` under KVM, so Limine's parked CPUs spin there. With eight such
  CPUs on the 14-thread development laptop, b0044's calibration failed
  until the CPUs were released early. The hardware report, which leaves
  them parked, can still fail to calibrate there. Its TCG and KVM guests
  now start in x2APIC mode. `-cpu max,-x2apic` keeps xAPIC.
- Compare the [clock source and clock event roles](https://docs.kernel.org/timers/timekeeping.html)
  and the [x86 TSC synchronization discussion](https://docs.kernel.org/virt/kvm/x86/timekeeping.html#tsc-synchronization).
  Counter frequency and agreement across CPUs need separate checks.
- Intel SDM volume 2 describes CPUID leaves 15h and 16h. Linux v6.18
  [native_calibrate_tsc](https://github.com/torvalds/linux/blob/v6.18/arch/x86/kernel/tsc.c#L659-L735)
  demonstrates an Intel-specific fallback using base MHz with a valid
  ratio. Do not generalize it to every CPU.
- The [IA-PC HPET specification 1.0a](https://www.intel.com/content/dam/www/public/us/en/documents/technical-specifications/software-developers-hpet-spec-1-0a.pdf)
  covers the register block, period, enable bit, interrupt routing and main
  counter in sections 2.1 and 2.3. Section 3.2.4 defines the ACPI HPET table.
  RealOS accepts a 1 KiB block on a 1 KiB boundary.
- The [Intel 8254 data sheet, mode 0](https://www.scs.stanford.edu/26sp-cs212/pintos/specs/8254.pdf#page=11)
  describes the load edge and terminal count. In [QEMU's PIT model](https://github.com/qemu/qemu/blob/v11.1.4/hw/timer/i8254.c#L127-L195),
  `pit_ioport_write` loads a two-byte count only on the high byte.
  Observe the low-to-high transition after that write.
- Intel SDM volume 2 covers `RDTSC` and the serializing `CPUID` instruction.
  [AMD's discussion of dispatch serialization](https://www.amd.com/content/dam/amd/en/documents/processor-tech-docs/programmer-references/software-techniques-for-managing-speculation.pdf#page=4)
  explains why assuming a serializing `LFENCE` is insufficient.
- Intel SDM volume 3 describes the local APIC timer's one-shot and
  TSC-deadline modes, the divide configuration and the ordering of an
  xAPIC LVT write before a WRMSR to IA32_TSC_DEADLINE.
  [Linux v6.18 apic.c](https://github.com/torvalds/linux/blob/v6.18/arch/x86/kernel/apic/apic.c)
  divides the countdown by 16 and fences after selecting TSC-deadline
  mode in `__setup_APIC_LVTT`. `lapic_timer_shutdown` masks the timer and
  also clears its count. `apic_validate_deadline_timer` disables the mode
  for early microcode on some Haswell to Kaby Lake models.
- QEMU 11.1.4's TCG accelerator warns that it does not support
  `tsc-deadline`, so the QEMU suites use the one-shot timer. KVM provides
  the TSC deadline with `-cpu max`, which `make smoke` uses when
  `/dev/kvm` is available.
- Under OVMF at 1080p, Limine 12.11.3 needs about 126 MiB of guest RAM
  before it loads the kernel. A 128 MiB guest held b0034 but not the
  slightly larger b0039, so the USB cases use at least 256 MiB.
- QEMU 11.1.4's TCG accelerator cannot report the invariant TSC flag.
  `-cpu max,+invtsc` warns that TCG doesn't support it. The QEMU suites
  therefore exercise the path without the flag. The Dell reports it.
- The [locking guide](https://docs.kernel.org/locking/locktypes.html)
  distinguishes CPU-local interrupt and preemption control from mutual
  exclusion between CPUs. RealOS defines its own [locking rules](ARCHITECTURE.md#concurrency).
- Linux v6.18 elects one panicking CPU with `panic_cpu` in
  [panic.c](https://github.com/torvalds/linux/blob/v6.18/kernel/panic.c#L301-L316).
  [native_stop_other_cpus](https://github.com/torvalds/linux/blob/v6.18/arch/x86/kernel/smp.c#L149-L242)
  sends a stop IPI, waits up to a second, then sends NMIs and waits 10 ms.
  RealOS's [crash reports](DESIGN.md#crash-reports) follow the election and
  the one-second bound, but send NMIs at once.
- The doorbell relies on sequentially consistent fences, as described for
  [`core::sync::atomic::fence`](https://doc.rust-lang.org/core/sync/atomic/fn.fence.html)
  and C++20 [atomics.fences]. A fence on each side orders a store before
  a later load. Without one, x86 lets the load pass the store, as Intel
  SDM volume 3 shows under "Loads May Be Reordered with Earlier Stores to
  Different Locations".

## Clock

The [MC146818A datasheet](https://www.scs.stanford.edu/23wi-cs212/pintos/specs/mc146818a.pdf)
describes SET in register B and the valid RAM and time bit in register D.
The [OSDev CMOS notes](https://wiki.osdev.org/CMOS) cover the register
map, update-in-progress flag, status register B formats and the NMI bit.
Compare the consistent read and the century window with
[Linux v6.18 rtc-mc146818-lib.c](https://github.com/torvalds/linux/blob/v6.18/drivers/rtc/rtc-mc146818-lib.c).
ACPI 6.6 section 4.8.2.4 defines the FADT CENTURY index (offset 108) and
section 5.2.9.3 the IA-PC boot flag for an absent CMOS clock (bit 5).
QEMU's `-rtc base=` option sets the guest clock for the smoke test.

## Data disk

- The [DMA mapping guide](https://docs.kernel.org/core-api/dma-api-howto.html)
  explains the distinction between CPU, physical and device addresses
  and the lifetime of a mapping. Use it when replacing the polled driver.
- The [NVM Express Base Specification 1.4c](https://nvmexpress.org/nvm-express-specification-archives/)
  matches the Dell's NVMe 1.4 drive. Section 3.1 lists the controller
  registers, section 4.3 PRP entries, section 7.6.1 initialization and
  7.6.2 shutdown. Figures 104 and 124 give queue entry layouts, 245 and 247
  the Identify data. Section and figure numbers in `src/nvme.rs` refer to
  this revision.
- Compare initialization, queue creation and shutdown with Linux
  [drivers/nvme/host/pci.c](https://github.com/torvalds/linux/blob/v6.18/drivers/nvme/host/pci.c).
- QEMU's [NVMe emulation](https://www.qemu.org/docs/master/system/devices/nvme.html)
  describes the device and its `mdts` limit. Its [PCI ID list](https://www.qemu.org/docs/master/specs/pci-ids.html)
  assigns `1b36:0010` to `-device nvme`, the only controller this build
  drives. The smoke test injects write errors with
  [blkdebug](https://www.qemu.org/docs/master/devel/testing/blkdebug.html).
- PCI configuration mechanism #1 and the type 0 header come from the PCI
  Local Bus Specification 3.0, sections 3.2.2.3.2 and 6.1.
- `src/store.rs` uses CRC-32C, listed as CRC-32/ISCSI in the
  [CRC catalogue](https://reveng.sourceforge.io/crc-catalogue/17plus.htm)
  with check value `0xe3069283`. A host test compares against it.

## Keyboard discovery

See the IA-PC boot architecture flags in the
[ACPI 6.6 FADT](https://uefi.org/specs/ACPI/6.6/05_ACPI_Software_Programming_Model.html#fixed-acpi-description-table-fadt).
For v0.1.1 compare controller detection, bounded flushing and stable
control-byte reads with [Linux v6.18 i8042.c](https://github.com/torvalds/linux/blob/v6.18/drivers/input/serio/i8042.c)
and [ACPI/PNP detection](https://github.com/torvalds/linux/blob/v6.18/drivers/input/serio/i8042-acpipnpio.h).
RealOS uses its own driver and the local Dell hardware report. Host tests
simulate a clear FADT flag alongside a responding controller. QEMU tests
exercise present and missing devices as well as polling with no timer.

## Identify a build

The [Dell baseline](DESIGN.md#hardware-record) has an annotated Git tag
in the original local history, which predates the GitHub import.
Its message records the full kernel build ID and SHA-256 digests of the
original USB image and ELF. The tag points to the source commit and
does not contain the binaries. In a repository with the tag, run

```sh
git show -s v0.1.1-b0003
git rev-parse 'v0.1.1-b0003^{commit}'
```

For the original pair in `target/`, compare the digests and kernel ID with
the tag. Adjust the paths if the files are archived elsewhere.

```sh
sha256sum target/RealOS-v0.1.1-b0003.raw target/RealOS-v0.1.1-b0003.elf
readelf -n target/RealOS-v0.1.1-b0003.elf
```

The original `RealOS-v0.1.1-b0003.zip` also includes `SHA256SUMS`. Run
`sha256sum -c SHA256SUMS` inside the extracted directory. Its README was
written before the successful hardware test.

[Build numbering](../scripts/version.py) combines the package version in
[Cargo.toml](../Cargo.toml) with a counter in `.realos-build`. The counter
is local and increments before compilation, so gaps are expected. Rebuilding
a commit makes a new build. Fresh clones use `LAST_SHARED_BUILD` in the
script as a lower bound. Advance it after preparing a delivery. If another
checkout has reserved higher numbers, raise the local counter to match
before running Make. Never lower it.

`target/realos.img` and `target/realos-usb.img` point to the most recent
ordinary and USB images respectively. They can refer to different builds.
Archive the numbered files outside `target/` with the commit, checksums
and test notes. The owner's checkout keeps one folder per label in a
`realos-builds/` folder beside it, starting with b0022. Use the matching ELF even if a newer one has the same
source version.

## Capturing a fault

The exception stubs follow the interrupt stack and exception descriptions in
the [Intel manual](https://www.intel.com/content/www/us/en/developer/articles/technical/intel-sdm.html)
(volume 3, Interrupt and Exception Handling). Compare the
[vector and error code table](https://wiki.osdev.org/Exceptions) with
`kernel/irq.S` and `crash::Frame` together. The diagnostic CPU feature list
uses the CPUID leaf tables in volume 2.

Keep the unstripped ELF for every physical test. Match the 16 hexadecimal
digits printed on screen to the first 16 of the ELF build ID. Use the
reported RIP to find the interrupted code. CR2 is the virtual address of
the failed access on a page fault.

```sh
elf=target/RealOS-v0.1.1-b0003.elf  # substitute the photographed build number
readelf -n "$elf"
addr2line -f -C -i -e "$elf" 0xADDRESS_FROM_RIP
```

See the Intel manual, volume 3, for four-level paging, invalidation,
64-bit TSS layout and interrupt stack switching. The Limine sections on
memory layout, executable address and machine state at entry cover the
initial image offset, selectors and control registers. The
[Writing an OS in Rust discussion of double faults](https://os.phil-opp.com/double-fault-exceptions/)
explains why a CPU entry stack matters when the old stack is unusable.

`make crash-test` uses a separate kernel labeled `-test` for 16 injected
crash cases and four multicore checks. Its ELF is
`target/diagnostics/x86_64-unknown-none/release/realos`.
The crashes cover two panic stages, a panic on another CPU, a CPU that
ignores the stop request, an invalid instruction, a null read, a kernel
stack guard, a double fault during page-fault entry, writes to code and
descriptor memory, stack execution, an absent direct-map alias, the heap
guard, allocation failure, a masked local timer and a fault after a
completed report. The [multicore checks](DESIGN.md#evidence-3) also
verify that `selftest` identifies the failing row and that pressing Esc
before the idle test finishes leaves no misleading totals.

The regular ELF has no injection switches. Five more boots use that
kernel with a hidden TSC, no calibration sources, a missing keyboard
controller, a PIC shell without a PIT or a QEMU-injected NMI. The tests
check the report, matching build, screen stability and applicable source
addresses or linker symbols.

The entry stack label comes from the address of the actual saved frame.
The reporter halts the boot CPU and leaves the report visible. It cannot
recover execution. Before framebuffer validation, diagnostics are serial
only. Failure during early descriptor setup, corruption of the reporting
path itself, a triple fault or power loss may still leave no report.
Machine-check delivery has a reserved stack but has not been exercised.
