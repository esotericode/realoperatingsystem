# RealOS architecture

This document describes the operating system RealOS is growing into. The
[design notes](DESIGN.md) record what exists today and why. The
[roadmap](ROADMAP.md) orders the work. Every step on the roadmap should
move the code toward this picture. When a shortcut is unavoidable, it is
labeled as a stopgap and listed [below](#what-todays-code-becomes).

Change this document deliberately. Record each decision and its reason in
the [decision log](#decision-log). Decisions marked *proposed* are the
agents' recommendations and await the owner's review.

## Goals

- **A modern operating system for current PCs.** It uses every CPU core.
  Programs run side by side, each in its own protected memory. It has a
  graphical desktop. It is fast and stable.
- **Built mostly by us, in Rust.** Open-source code is ported or studied
  where that saves real effort, such as firmware interpreters, font
  rasterizers or image formats.
- **Done right.** Foundations come before features that depend on them. Code
  that will be replaced is labeled as a stopgap when it is written.
- **Enjoyable and understandable.** Each step still gives the owner
  something to try. The code stays readable enough to learn from.

Non-goals: legacy hardware such as BIOS boot, floppy and optical drives,
spinning disks or 32-bit CPUs. Also out of scope: Linux or POSIX binary
compatibility, other CPU architectures and multi-user server features.

## Hardware baseline

RealOS targets 64-bit Intel and AMD PCs about as new as the Dell or newer.
As a guide, that means Intel Core 11th generation or AMD Ryzen 5000 and
later. Such machines have UEFI firmware, ACPI tables, PCI Express with
memory-mapped configuration (ECAM), NVMe storage, xHCI USB controllers,
message-signaled interrupts (MSI and MSI-X), several cores and an
invariant time stamp counter (TSC).

- **Required.** 64-bit long mode with four-level paging, NX, write
  protection, a TSC and a local APIC. The kernel checks these at boot and
  says clearly what is missing.
- **Used when present, with a fallback.** An invariant TSC, x2APIC, the
  TSC-deadline timer, PCID and INVPCID, SMEP and SMAP, FSGSBASE, XSAVE and
  1 GiB pages. The hardware check shows which are in use.
- **Legacy devices that modern machines still use stay supported.** The
  Dell's built-in keyboard is an i8042 device emulated by the embedded
  controller. The CMOS clock gives the date. The PIT remains a fallback
  for calibrating the TSC.
- **Not supported.** BIOS boot, ISA devices, floppy and optical drives,
  IDE, spinning disks and the legacy PIC as a normal interrupt path.

The **reference machine** is the owner's Dell Latitude 5520. It has an
11th-generation Intel Core CPU with 4 cores and 8 threads, an invariant
TSC with a TSC-deadline timer, x2APIC, HPET and MCFG tables, and an NVMe
SSD that uses MSI-X. Its touchpad is HID over I2C behind an Intel LPSS I2C
controller, with a GPIO-routed interrupt. It sleeps only through s2idle
(modern standby). It has no S3.

The **reference virtual machine** is QEMU's q35 machine with OVMF. Tests
also run the older i440fx machine while that costs nothing. Other machines
are supported through discovery, not special cases. Drivers match devices
by class where they can, and quirks live in the driver with a citation.
QEMU's other device models give cheap evidence that the Dell's devices are
not the only ones that work.

## Kernel structure

RealOS has a monolithic, preemptive, multiprocessor kernel, like Linux.
The scheduler, memory manager, drivers and filesystems run in the kernel.
Programs run in user mode, each in its own address space. Separate
user-mode drivers, as in a microkernel, are not planned.

The code keeps its two-part layout:

- **`src/`** holds hardware-independent logic: parsers, data structures,
  allocators, decoders and the bookkeeping behind drivers. It builds and
  runs its tests on the host. Most new logic belongs here.
- **`kernel/`** holds the code that touches hardware, page tables and CPU
  state, and the glue around `src/`. Its unsafe boundaries are small and
  documented.

Within the kernel, these subsystems have clear interfaces:

| Subsystem | Responsibility |
| --- | --- |
| Architecture | Descriptor tables, interrupt and exception entry, CPU features, context switches, system call entry, APIC |
| Memory | Physical frames, kernel and user address spaces, the kernel heap, DMA buffers |
| Time | The clock, per-CPU timers, deadlines |
| Scheduler | Threads, per-CPU run queues, wait queues, sleeping locks |
| Platform | ACPI tables and the AML interpreter, PCI Express, interrupt routing, power |
| Drivers | Storage, input, display, USB and later network and audio, grouped by class |
| Block and files | Request queues, the page cache, partitions, the virtual file system (VFS), filesystems |
| Processes | Address spaces, handles, program loading, system calls |
| Console and diagnostics | The recovery text console, crash reports, the hardware check |

Interrupt handlers do bounded work, acknowledge the device and wake a
thread. Anything longer runs in a kernel thread.

## Concurrency

Every core runs kernel code, so all kernel code must be correct with
several CPUs running and interrupts arriving.

- **Per-CPU state.** Each CPU has its own area, reached through the GS
  base: its current thread, run queue, timer queue, interrupt stacks, GDT,
  TSS and APIC identity.
- **Locks.** Short critical sections use spinlocks. A spinlock that an
  interrupt handler can also take disables interrupts on the local CPU while
  held. Longer sections use sleeping locks once the scheduler exists. Simple
  counters and flags use atomics. A lock is never held across a sleep.
  DESIGN.md records the lock order.
- **No unguarded globals.** `static mut` is limited to boot code that runs
  before other CPUs start, with a comment explaining why it is safe.
- **Inter-processor interrupts** handle rescheduling, TLB shootdowns and
  stopping the other CPUs before a crash report.
- **Startup.** Limine's multiprocessor request starts the other CPUs at
  boot. s2idle, the Dell's only sleep state, keeps every CPU online, so
  RealOS needs no start sequence of its own for now.

## Time

- **Clock.** The TSC, converted to nanoseconds since boot. CPUs in the
  baseline mark it invariant: it runs at a constant rate, even in deep idle
  states. QEMU's TCG emulator does not set that flag, so the kernel must
  also handle an unmarked TSC. Its frequency comes from CPUID leaves 15h and
  16h when they report it. Otherwise RealOS calibrates it against the HPET,
  and failing that against the PIT. Wall-clock time is the CMOS clock at
  boot plus the monotonic clock.
- **Timers.** Each CPU programs its local APIC timer for its next deadline.
  It uses TSC-deadline mode when available and one-shot mode otherwise. An
  idle CPU takes no periodic ticks.
- **Waiting.** Code waits for a deadline, not a tick count. Threads sleep
  until a deadline or an event. Spinning is limited to short, bounded waits
  that the hardware demands.

## Memory

- **Physical memory.** The frame allocator manages usable RAM from the
  memory map. It gains contiguous allocations for DMA and large pages, and
  per-CPU caches when measurements call for them.
- **Kernel address space.** The higher half is shared by all address
  spaces. It holds the direct map of RAM, the kernel image, the heap, the
  device register window and per-CPU stacks with guard pages. Kernel pages
  are never both writable and executable.
- **User address spaces.** The lower half belongs to each process. The page
  fault handler maps pages on demand. Copy-on-write and memory-mapped files
  come later. SMEP and SMAP keep the kernel from executing or casually
  touching user memory. Copying to and from user memory goes through checked
  helpers.
- **Kernel heap.** It grows and shrinks with demand, taking frames from
  the frame allocator instead of reserving a fixed share at boot.
  Frequently allocated kernel objects get size-class caches.
- **DMA.** Drivers receive physically contiguous buffers from the memory
  subsystem. The Dell's VT-d IOMMU (its DMAR table) can later confine each
  device's DMA.

## Interrupts and devices

- **Controllers.** Each CPU has a local APIC, in x2APIC mode when
  available. The I/O APIC carries the remaining wired interrupts, such as
  the keyboard and GPIO-routed lines like the Dell's touchpad. PCI Express
  devices use MSI-X, or MSI when MSI-X is missing. A vector allocator
  assigns vectors per CPU. The legacy PIC remains a diagnostic fallback only.
- **PCI Express.** Configuration space is reached through ECAM, found in
  the ACPI MCFG table. The legacy configuration ports remain only for
  machines without MCFG, such as QEMU's i440fx.
- **Driver model.** The kernel enumerates PCI and ACPI devices and offers
  each to the drivers that match its class, vendor and device, or ACPI
  hardware ID. A driver can probe, start, stop, suspend and resume. It
  receives its registers, interrupt vectors and DMA buffers from the kernel.
  It offers a class interface: block device, input device, display or,
  later, network interface. Bus drivers such as xHCI handle hot-plug.

## Storage and files

- **Block layer.** Requests are queued and complete asynchronously. NVMe
  uses MSI-X and an I/O queue pair per CPU. A page cache serves file reads,
  writes and memory-mapped files.
- **Partitions.** GUID partition tables, through the existing reader.
- **VFS.** One namespace with mount points. Path parsing comes from today's
  `src/path.rs`. Programs reach files through handles.
- **Filesystems.**
  - *Proposed:* a RealOS-native filesystem for the system and the owner's
    files on the SSD. It is copy-on-write and checksummed, and it never
    overwrites live data. That extends today's disk format to real files,
    many of them and of any size. It gets its own design note before code.
  - FAT32 for the EFI system partition, where the boot loader and kernel
    live, and for USB sticks. Installing new builds from RealOS needs it.
  - Reading Linux filesystems is optional and later.

## Programs and the system interface

Decided: RealOS has its own system interface and no Linux personality.
Programs are written mainly for RealOS, and its own tools come first.

- **Executables** are statically linked ELF64 files that run in ring 3 in
  their own address space. Programs enter the kernel with SYSCALL. The set
  of system calls is small, numbered and versioned.
- **Handles.** Every kernel object a program uses is reached through a
  handle, a small per-process integer like a Unix file descriptor. Objects
  include files, directories, processes, threads, pipes, shared memory,
  timers and devices such as the display. Per-handle rights can come later.
- **Spawn, not fork.** A process starts a new program from an executable
  and passes it handles explicitly. This is simpler than fork and suits
  threads.
- **Familiar conventions, no compatibility promise.** Files are byte
  streams. Paths use `/`. Programs have a working directory, environment
  variables, an exit status and standard input, output and error. Pipes
  connect programs. These cost little, and they keep a later compatibility
  library possible.
- **The RealOS user library** (working name `realos-user`) gives Rust
  programs system call wrappers, an allocator, threads, I/O and text
  formatting. Programs start as `no_std` with `alloc`. Porting Rust's
  standard library as a new target can follow if it proves worthwhile.
- **Ported code** is mostly libraries and algorithms, compiled from source:
  font rasterizers, image and compression formats and firmware
  interpreters. C is fine where that is the source language. If a whole
  POSIX program is ever worth porting, a small C library in user space can
  translate its calls. The kernel never grows a second personality.
- **Programs replace built-ins.** The shell, the editor and the other tools
  become programs. The kernel keeps a minimal recovery console.
- **Isolation.** A program cannot corrupt another program or the kernel.
  A crashing program is reported and the system carries on. Users and
  permissions can come later if RealOS needs them.

## Graphics and input

- **Today** the kernel draws a text console on the UEFI framebuffer.
- **The desktop** is a compositor program that owns the screen. Programs
  draw their windows into shared-memory buffers. The compositor arranges
  the windows and routes input events to them over its own protocol, in the
  spirit of Wayland.
- **The kernel provides** the framebuffer mapping, later a GPU driver,
  input event devices and timers for frame pacing.
- **Input drivers.** The i8042 keyboard on the Dell. USB keyboards and mice
  through xHCI and the HID class. The Dell's precision touchpad through the
  LPSS I2C controller and HID over I2C, which needs ACPI.
- **Rendering** starts in software, which is enough for a simple desktop
  at the Dell's 1920×1080. Intel Xe acceleration is optional and far off.
- **Recovery.** The kernel's text console stays reachable even when the
  compositor fails.

## Firmware and power

- **ACPI tables** are parsed by RealOS's own validated code, as today.
- **AML interpreter.** Battery, lid, buttons, the embedded controller,
  thermal zones, device power, s2idle, Dell hotkeys and interrupt routing
  all depend on running the firmware's AML code. *Proposed:* port an
  existing interpreter rather than write one. The candidates are ACPICA,
  which Linux and FreeBSD use, and uACPI, a newer MIT-licensed interpreter.
  Choose when that milestone starts. Today's `\_S5` reader is a stopgap
  until then.
- **Sleep.** The Dell supports only s2idle, which needs device power
  management and deep CPU idle states, not an S3 sequence.
- **CPU power.** Idle cores use MWAIT idle states. Performance follows
  Intel's hardware P-states (HWP) or AMD's CPPC.

## Reliability and diagnostics

- **Crash reports** stay, now naming the CPU. Other CPUs are stopped first.
- **Kernel safety.** The kernel never trusts a program's pointer or length.
  No memory is both writable and executable.
- **Testing.**
  - Logic is tested on the host, including corrupted input for every parser
    of untrusted data.
  - QEMU suites boot the real kernel with one and with several CPUs.
  - The Dell is tested at milestone boundaries. Each kind of evidence is
    reported separately.
- **Performance.** Measure before optimizing. The latency benchmark
  described in DESIGN.md is the first measurement to build.

## Build

- Stable Rust for the kernel, the shared library and programs.
- Clang for ported C. Assembly stays at the smallest necessary boundary.
- One Cargo workspace grows a user library and program crates beside the
  kernel. The first programs travel as Limine modules. Later programs come
  from the filesystem.
- Make remains the entry point, with numbered builds as today.

## What today's code becomes

| Area | Today | Verdict |
| --- | --- | --- |
| Boot | Limine loads one ELF through UEFI | Keep |
| Descriptors and exceptions | One GDT, TSS and IDT, separate exception stacks, crash reports | Evolve: one set per CPU |
| Physical memory | Single-owner bitmap frame allocator | Evolve: shared safely between CPUs, contiguous runs, per-CPU caches when measured |
| Kernel page tables | Own tables, no page both writable and executable, direct map, guard pages | Keep, and add user address spaces, SMEP and SMAP, PCID |
| Kernel heap | First-fit bitmap in a fixed window: a quarter of free RAM, at most 64 MiB | Evolve: grows on demand, size-class caches |
| ACPI tables | Own validated parser for the tables in use | Keep |
| AML | Reads `\_S5` without an interpreter | Stopgap: replaced by the interpreter |
| Interrupt routing | xAPIC or x2APIC. The I/O APIC sends the timer and keyboard to the boot CPU, with a PIC fallback | Evolve: per-CPU APICs and MSI-X. The PIC stays diagnostic only |
| Time | PIT ticks at 100 Hz. Waits count ticks or a TSC budget | Stopgap: replaced by the TSC clock and APIC timers (next task) |
| Restart and power-off | ACPI reset register, i8042 reset, ACPI S5 | Keep. S5 values come from the interpreter later |
| CMOS clock | Validated reader | Keep, for wall-clock time at boot |
| Keyboard | i8042 with an interrupt queue, and a polled path for the hardware check | Keep, as one input driver of several |
| PCI | Legacy configuration ports | Evolve: ECAM through MCFG |
| NVMe | Polled, one command at a time, bounce buffer, read-only mode | Evolve: MSI-X, a queue pair per CPU, asynchronous requests |
| Partition tables | GPT reader | Keep |
| Disk format | Whole file tree in RAM, saved as one snapshot | Stopgap: replaced by the VFS and the RealOS filesystem |
| File tree | RamFiles: 1,024 entries, ASCII files of up to 1 MiB | Stopgap: replaced by the VFS. Path parsing and document logic are reused |
| Shell and editor | Built into the kernel | Become programs. The line editor and document logic are reused |
| Console and video | Text cells on the UEFI framebuffer | Keep, as the recovery console |
| Scenes | `sky` and `flight` in the kernel | Keep for now. They become programs later |
| Tests | Host tests and QEMU smoke, crash and USB suites | Keep, and add runs with several CPUs |

## Licensing

The project has no license yet. That is the owner's decision, and it
matters before significant ported code arrives. Until then, copy only code
under permissive licenses such as MIT, BSD, Apache-2.0, ISC or zlib, and
keep its notices in `licenses/`. GPL code may be read to understand
hardware, but not copied.

## Decision log

| Date | Decision | Status |
| --- | --- | --- |
| 2026-12-15 | Target modern Intel and AMD PCs about as new as the Dell. No legacy hardware support | Owner |
| 2026-12-15 | Do it right: foundations before features, stopgaps labeled | Owner |
| 2026-12-15 | Monolithic kernel with drivers inside, like Linux | Owner |
| 2026-12-15 | Own system interface: handles, spawn, familiar conventions, no Linux ABI. Rust user library first | Agent, delegated by the owner |
| 2026-12-15 | Reading the Dell's SSD is allowed. Writing or erasing it needs the owner's go-ahead | Owner |
| 2026-12-15 | Until the owner chooses a project license, copy only permissively licensed code | Agent default |
| 2026-12-15 | Limine starts the other CPUs at boot | Proposed |
| 2026-12-15 | RealOS-native copy-on-write filesystem, plus FAT32 for the EFI partition | Proposed |
| 2026-12-15 | Port ACPICA or uACPI rather than write an AML interpreter | Proposed |

## Open questions

- The project license.
- The RealOS filesystem's on-disk design.
- ACPICA or uACPI.
- Whether to port Rust's standard library.
- When to use the IOMMU.
- When networking matters. Ethernet is simpler than Wi-Fi, which needs
  firmware files.
