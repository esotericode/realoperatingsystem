# RealOS architecture

RealOS is an independent, general-purpose operating system for modern PCs.
We build it in Rust for the pleasure of understanding and using a computer
we made our own. A good day on RealOS might include editing source, running
a build in the background and opening a second window to see how it works.
Typing should still feel immediate. A failing program should cost us only
that program.

This is the **target design**. The [design notes](DESIGN.md) describe what
runs today. The [roadmap](ROADMAP.md) gives the next experiments. The
[decision log](#decision-log) separates commitments from proposals. A
temporary implementation has a specific [reason to replace it](#what-todays-code-becomes).

## Goals

- Run independent applications in protected memory. Use available cores
  when work can run in parallel and let idle cores sleep.
- Keep the responsive keyboard, comfortable text and clear errors of the
  [first Dell sessions](DESIGN.md#hardware-record) as the desktop grows.
- Make it practical to write, debug and port software. Keep the kernel
  small enough to understand and test each change in isolation.
- Protect saved work across crashes and upgrades. Keep a way to recover
  even if the normal desktop, boot volume or newest kernel fails.
- Do it right, even when that takes longer. Build foundations before the
  features that depend on them, so code written now survives threads,
  programs and more CPUs.

The initial scope excludes BIOS boot, 32-bit CPUs, other instruction sets,
legacy storage drivers, Linux binary compatibility and multi-user server
administration. Portable source and libraries are welcome.

## Hardware baseline

The **Dell Latitude 5520** is the first physical reference. Its four cores
and eight logical processors, i8042 keyboard, I2C touchpad, NVMe drive and
1080p display give us concrete cases. QEMU q35 with OVMF is the repeatable
virtual reference. Keep i440fx while it usefully tests alternative paths.

The owner's scope is Intel and AMD PCs about as new as the Dell or newer,
with SSD storage. Design and test for those. Within that scope, support
follows capabilities. Discover them and report what is present, what is
enabled and why a fallback was selected. Avoid CPU generation cutoffs and
machine-wide vendor tests. An older machine with the required features
may work, but supporting it is not a goal.

| Scope | Target and fallback |
| --- | --- |
| Kernel boot | x86-64 UEFI, four-level paging, write protection, NX and a TSC. The normal interrupt path targets a local APIC. Name missing requirements in the earliest usable diagnostic. |
| Platform | Discover topology, timers and routing from ACPI. Prefer PCI Express ECAM when available. Keep the legacy PCI configuration path for machines that need it. |
| Optional acceleration | Detect invariant TSC, TSC deadline, x2APIC, PCID, INVPCID, SMEP, SMAP, FSGSBASE, XSAVE and large pages independently. Check enabled state before use and test the fallback. |
| Per-device support | Select drivers by class, IDs and capabilities. Keep documented quirks in the affected driver. Missing storage still permits a RAM session. Missing input still permits a hardware report. |

Modern PCs can still use older interfaces. Keep the Dell keyboard and CMOS
clock, PIT calibration where needed and the PIC diagnostic path. Exercise
one and several CPUs, missing devices and optional features switched off.
Record separately what ran in emulation and on each physical machine.

## Kernel structure

A modular monolithic kernel runs the scheduler, memory manager, device
drivers and filesystems in kernel mode. Applications and desktop services
run in user mode. The kernel owns resource access. Applications own their
interface, data formats and everyday policy.

- `src/` contains hardware-independent logic with host tests. Keep reusable
  algorithms independent of privileged code and the shell.
- `kernel/` contains hardware access, CPU state, page tables and kernel
  integration. Document each unsafe boundary, including who else can
  access the same memory and when.
- The planned Cargo workspace adds a user library, small shared interface
  definitions and program crates. Keep the shared definitions independent
  of kernel layout. Programs must be buildable without linking the kernel.

An interface should say who owns the resource, which operations can block,
how failure is reported and how the resource is released. Start with a
real caller. Replace an implementation behind that boundary and rerun the
caller's tests before removing the old path.

## Concurrency

**Before a second CPU or a preemptible thread can use a subsystem**, list
its shared state, interrupt callers and lock order. An exclusive owner is
often enough. For example, a console thread can own the display while
other threads send it work.

- **Per CPU.** Each logical CPU owns its scheduler state, current thread,
  timer queue, APIC identity, GDT, TSS and guarded exception and reporting
  stacks. Keep a thread on its CPU while it borrows CPU-local state.
- **Locks.** Use short spinlocked sections with preemption disabled.
  If a local interrupt can take the lock, save and disable local interrupts
  before locking and restore the previous state on release. Other CPUs
  still need mutual exclusion. Never block while holding a spinlock.
  Sleeping locks belong in thread context. Record lock order with each
  subsystem and avoid calling external callbacks while locked.
- **Interrupts.** Acknowledge the device, capture bounded work and signal
  a waiter. Defer allocation, blocking I/O and drawing to threads. Publish
  queue data before signaling. An atomic counter alone cannot protect a
  multi-step change to a queue.
- **Scheduling.** Guard each thread stack. Start with preemptible threads
  on one CPU, then distribute runnable work. A thread may be running on
  only one CPU. Wake a remote idle CPU when its work changes. Exercise
  migration, starvation, cancellation and wakeups that race with sleep.
- **Crashes.** Elect one reporter. Ask peers to stop, bound the wait and
  report missing CPUs. The reporter needs no normal locks, allocator or
  compositor. Keep the initial fault and CPU identity visible.

### Processor startup

Limine's multiprocessor request starts the other CPUs and parks them.
[Paging](../kernel/memory/paging.rs) maps bootloader-reclaimable memory
read-only, and the [protocol](REFERENCES.md#processor-startup-and-timekeeping)
requires writing each processor's entry pointer. The kernel writes it
through a temporary writable mapping and removes that mapping before any
other CPU loads the kernel's page tables. Each CPU's state is prepared
and published before release. Parked CPUs still use loader memory, which
stays reserved. The one-CPU path and the early USB report never release
the CPUs. See [processors](DESIGN.md#processors) for the steps and the
evidence.

## Time

Use **monotonic time** for elapsed intervals, deadlines and scheduling.
It must never go backwards across a CPU migration. Use a separate wall
clock for calendar time. Preserve the unknown time zone of the firmware
clock. Adjusting the calendar must leave deadlines unchanged.

Separate the clock that reads time from the timer that wakes a CPU. Prefer
a validated TSC converted to nanoseconds. Check its rate and cross-CPU
agreement separately. If a source is unreliable, select a verified
alternative or constrain scheduling to CPUs with a consistent clock.
See the [boot clock and its limits](DESIGN.md#clock).

Use the local APIC in TSC-deadline or one-shot mode. Sleep until the next
event or deadline. Keep early boot and hardware polling bounded even if
the expected interrupt never arrives.

## Memory

- **Frames and mappings.** Track ownership of physical frames. Share the
  supervisor-only upper half across address spaces. Maintain guard pages
  and prevent writable aliases of executable pages. Invalidate obsolete
  translations on all affected CPUs before returning frames for reuse.
- **Processes.** Give each process its own lower half. Start with explicit
  mappings and checked copies across the user boundary. Validate ranges,
  permissions and lengths, and handle a fault during a copy. Add demand
  paging, file mappings and copy-on-write when a caller requires them.
- **Heap.** Make allocation safe under contention before sharing the heap.
  Keep ordinary exhaustion recoverable. Grow beyond the boot window when
  needed. Add caches or per-CPU pools only for a demonstrated workload.
- **Device memory.** A DMA mapping gives the driver device-visible addresses,
  direction, length and a lifetime. Keep CPU pointers and physical frame
  numbers separate from those addresses. Start with a simple bounce buffer.
  The interface should also admit scatter/gather and IOMMU translation.
  Keep buffers pinned until completion or a confirmed stop. A timeout alone
  does not release them. See the [mapping reference](REFERENCES.md#data-disk).

## Programs and the system interface

Start with statically linked ELF64 programs in ring 3. Load the first
executables from Limine modules and later use the same loader for files.
Validate the image and mappings before starting a thread. A process owns
an address space, a handle table, a working directory and one or more
threads. Save and restore each thread's complete enabled CPU state,
including floating-point and vector state.

Keep the native system call interface small and versioned. Use the
x86-64 `SYSCALL` instruction for entry. Start with
`spawn`, explicit handle inheritance, console I/O, wait and exit. Add
calls when a program needs them. Define argument widths, errors, partial
results and ownership across the boundary. Avoid exposing internal Rust
layouts. Use familiar paths, arguments, environment variables, standard
streams and exit status. No `fork` or Linux kernel ABI is required.

### Handles and object lifetimes

A handle is a process-local reference to a typed kernel object with
explicit rights **from the first program**. A child receives only handles
passed to it. A lookup checks the type and the rights required for the
operation. A duplicate or transfer may retain or narrow rights.
It can never widen them.
An integer from another process grants no access by itself.

Distinguish an object from a handle to it. Closing a handle removes that
reference. An active operation or mapping holds its own reference until
completion or safe cancellation. Prevent stale handles from selecting a
different object after slot reuse. On exit, cancel outstanding waits,
close handles and release mappings. Reclaim an object when its last user
and any device activity are gone. Allow a parent to collect exit status
without retaining the child's entire address space.

A bad user pointer, crash or forced termination must leave other programs
and the recovery console usable. Bound resources such as queued messages
and handles. Report exhaustion to the caller.

## Interprocess communication

Give programs and kernel threads a common way to wait for several events.
An editor should be able to
sleep until a key arrives, a save finishes, a peer closes or a deadline
expires. Drivers and the scheduler need the same reliable wakeup rules
before the first user program exists.

| Primitive | First use | Contract |
| --- | --- | --- |
| Wait and notification | Keyboard and timer | Subscribe and recheck readiness without losing a wakeup. Return the ready source or a timeout, closure or cancellation result. Clean up every registration. |
| Pipe | Connect two programs | Bounded byte stream with partial I/O, backpressure and end of stream after the last writer closes. |
| Channel | Requests and replies between programs | A successful send moves attached handles into the queue. A failed send leaves them with the sender. Bound the queue and close unclaimed handles if the receiver exits. |
| Shared memory | Pixel buffers | Map the same object into two processes with separate permissions. Exchange ownership of each frame over a channel before reusing it. |

Keep service protocols in user space. A future clipboard, audio service
or desktop can use these primitives without a new system call per feature.
Test a full queue, a peer exiting mid-request, cancellation during a wait
and a transferred handle with insufficient rights.

## Application development and portability

Make it easy to build a useful program outside the kernel tree. The first
SDK should provide a Rust user library (working name `realos-user`), a
target and linker configuration, a small example and a command that runs
it in QEMU. Include symbols, per-process fault reports and a way to match
a reported address to the program and build.

Begin with `no_std` and `alloc`. Wrap system calls, memory allocation,
I/O, threads, time and IPC in the library. Exercise the interface by
porting a small library from source. Document version changes and test
compatibility with the examples before promising a stable application ABI.

Keep a path open to Rust `std` and a user-space C library that adapts
familiar file, time and threading APIs. Evaluate them against real ports,
such as a text renderer, Lua or SQLite. Put compatibility helpers in user
space. Neither a POSIX application interface nor binary compatibility is
a prerequisite for the first native tools.

## Interrupts and devices

Discover PCI Express devices through MCFG and ECAM where available, and
platform devices through ACPI. Route wired interrupts through the I/O APIC.
Use the local APIC on each CPU and allocate vectors for MSI-X or MSI when
supported. Handle limited vectors and missing capabilities explicitly.

A driver matches a device, claims resources, starts, stops and releases
them. Give it register mappings, interrupt routes and DMA mappings. Stop
accepting work, wake callers and drain or safely cancel requests before
removal. Add suspend, resume and hot-plug through this lifecycle. Keep
hardware details behind class interfaces for input, display, block
storage and later networking and audio.

## Storage and files

- **VFS.** Mount filesystems in one namespace. Paths identify entries,
  open handles identify objects, and each process resolves relative paths
  against its own directory. Files contain arbitrary bytes. Encoding,
  editing limits and drafts belong to applications. Keep the useful path
  splitting logic and isolate today's ASCII and size restrictions.
- **Block I/O.** Use bounded asynchronous requests with explicit completion,
  cancellation and flush behavior. Let threads sleep while waiting. Start
  with the queues and vectors the controller can provide. Scale queue
  count when useful. GPT describes partitions independently of their contents.
- **Persistence.** Define when a successful save survives power loss, what
  a reader sees during replacement and how a failed write is reported.
  Preserve the last good version and the editable draft. The current
  [snapshot store](DESIGN.md#data-disk) remains useful for these tests.
- **Formats.** Keep a RAM filesystem. Plan FAT32 for EFI boot files and
  removable media. Choose the general-purpose disk format after comparing
  existing options with a native, checksummed copy-on-write design. Test
  crash recovery, repair, space exhaustion, format upgrades and the cost
  of maintenance before committing. A page cache must respect flushes
  and give memory back under pressure.

## Installation and recovery

Separate booting, updating the system and owning personal files. Design
the disk layout around all three. Stage a candidate kernel and its matching
programs beside a known-working set. Verify the candidate before selecting
it. Keep the previous set bootable until a successful boot is confirmed.
Offer manual selection and a fallback after a failed trial. Preserve the
old system's ability to read the data volume across a rollback or provide
an explicit migration and recovery plan first.

Keep an independent recovery image on USB. It must reach diagnostics
without a working desktop or installed filesystem. Rehearse interrupted
updates and rollback on disposable QEMU disks before changing the Dell.
Reading its SSD is allowed. Obtain the owner's approval for the specific
physical write or erase at the time.

## Graphics and input

Start with a user program drawing into a bounded surface while the
console owns presentation. A surface describes size, stride, pixel format
and the area that changed. Give ordinary programs access only to their own
buffers. Route input as device-independent events. Separate physical keys
and pointer motion from text entry so applications can later accept
Unicode text and different layouts.

Move presentation, focus and input routing to a user-space compositor.
It owns the display, receives shared surfaces over channels and returns
buffers when done. Pace frames with deadlines, redraw damaged areas and
preserve readable scaling. Keep font and text layout in user libraries.
Start with software rendering. GPU acceleration can replace that backend.

Preserve the 32-pixel Noto Sans Mono default on the Dell at 1080p and
make scaling adjustable. A recovery key must let the kernel reclaim the
display and keyboard even if the compositor stalls. Test that ordinary
programs cannot capture another window's keys or overwrite its surface.

## Firmware and power

Keep the validated ACPI table parser. Evaluate ACPICA and uACPI for
firmware methods needed by battery, lid, buttons, embedded controller,
touchpad routing, thermal management and device power. The limited `\_S5`
reader can retire once the replacement passes existing shutdown tests.

Keep the i8042 keyboard. Add USB HID keyboards and mice through xHCI,
then the Dell's HID over I2C touchpad through LPSS and GPIO. Plan for
s2idle on this Dell. Coordinate device suspension, wake sources, clock
continuity and CPU idle states. Choose CPU power controls by capability.

## Reliability and responsiveness

Keep host tests for parsers, state machines and failure cases. Boot the
real kernel in QEMU with one and several CPUs. Test missing devices,
resource exhaustion and recovery. Record physical results separately
with the numbered image and kernel ID. Preserve the USB hardware report
before normal interrupt, keyboard and storage startup.

Use a familiar task as the check. Can I keep typing while another
program computes or saves? Does my draft survive a failed save? Can I
get back to the console? [Measure when a comparison can guide a change](DESIGN.md#when-to-measure-performance).
Keep speed targets tied to a demonstrated need.

## Build

Keep stable Rust, small assembly boundaries and Clang for ported C when
needed. Make remains the entry point. Preserve [numbered builds](REFERENCES.md#identify-a-build)
and matching symbols as the workspace expands to include applications.

## What today's code becomes

| Today | Keep or change | When |
| --- | --- | --- |
| UEFI, Limine and one kernel ELF | Keep. Plan processor handoff and retain boot module data safely. | v0.3 and v0.5 |
| TSC clock and local APIC deadline wakeups | Keep. Give each CPU its own timer and validate TSC agreement before CPU migration. The periodic PIT remains only on the PIC diagnostic path. | v0.3 |
| Wait loop that masks interrupts and blocks the calling thread | Keep its rule: register the wakeup under the lock, then sleep and check again. A doorbell covers producers on other CPUs. Blocking is a scheduler call and arming sets the thread's deadline in its CPU's scheduler, on the boot CPU today. | v0.4 |
| Per-CPU descriptors, blocks and guarded stacks, an owned frame pool and an elected crash reporter that stops other CPUs by NMI | Keep. Free a CPU's stacks only once CPUs can go offline. Add `swapgs` at the user boundary. | v0.5 |
| Each other CPU's 64 KiB kernel stack runs its idle loop and jobs | Keep for that CPU's idle loop once it schedules threads. | v0.4 |
| Kernel threads on the boot CPU: 128 slots, stacks kept mapped for reuse, cooperative stop by the owner that also ends waits | Keep the table, ownership and cancellation. Schedule on every CPU next. Return unused stacks once TLB shootdown exists. Reuse the stop request for forced termination at the user boundary. | v0.4 and v0.5 |
| Equal shares by virtual time on each CPU, half a slice of wake credit and 10 ms slices | Interim policy. Keep the events between `Core` and the kernel. Change weights, credit, slice and balancing behind them as responsiveness, throughput or power require, keeping a measured fairness bound. | v0.4 onward |
| One job slot per other CPU, posted by the boot CPU | Temporary. Run queues replace it, woken by the same doorbell and IPI, as the boot CPU's already are. | v0.4 |
| Spinlocks that record their holder, panic when the holder takes them again and hold off preemption | Keep. Add sleeping locks for long holds in thread context. | v0.4 |
| A boot check that CPUs agree on the TSC, reported but not enforced | Decide on offsets or pinning before threads move between CPUs. | v0.4 |
| Kernel page tables and guards | Keep. Add shared mapping rules, invalidation and process address spaces. | v0.3 through v0.5 |
| APIC routes, PIC fallback and keyboard queue | Keep diagnostics. Add safe wakeups and device-independent events. | v0.4 through v0.6 |
| Built-in shell, editor, `sky` and `flight` | Reuse editing and drawing code in programs. Retain a small kernel recovery console. | An experimental editor in v0.5 grows into the everyday tools of v0.6 |
| `RamFiles` owns text and the current directory | Temporary coupling. Keep drafts in the editor, move directories to processes and bytes to the VFS. | v0.6 |
| Polled QEMU NVMe and legacy PCI access | Evolve into asynchronous block I/O, ECAM and interrupt-driven NVMe. Keep read-only enforcement. | v0.7 |
| GPT and whole-tree snapshots | Keep GPT. Keep snapshots as a test backend until another format passes recovery tests. | v0.7 |
| ACPI tables, restart, CMOS clock and `\_S5` | Keep validated readers and power controls. Replace limited AML support after hardware parity. | v0.9 |
| Framebuffer console and keyboard check | Keep for recovery, including after a compositor failure. | Through v1.0 |
| Host, smoke, crash and USB suites | Keep. Extend each as its subsystem changes. | Every milestone |

## Licensing

The owner has yet to choose a project license. Until then, copy only
permissively licensed code such as MIT, BSD, Apache-2.0, ISC or zlib,
record the source revision and keep notices in `licenses/`. Study GPL
code for hardware behavior without copying it.

## Decision log

A decision gives future work a constraint. **Owner** marks a direction
the owner originated. **Owner-approved** marks an agent recommendation the
owner approved. Both carry the owner's authority. **Interim** holds until
the owner decides. A **proposal** needs evidence or owner review before
adoption. Record the reason when a decision changes.

| Date | Status | Direction and reason |
| --- | --- | --- |
| 2026-12-15 | Owner | Build for modern Intel and AMD PCs about as new as the Dell or newer, with SSDs. Discover features so the Dell can remain a reference without becoming a requirement. |
| 2026-12-15 | Owner | Approach RealOS as a serious, general-purpose OS that could become genuinely useful every day. Whether it replaces the owner's current OS will be discovered along the way. |
| 2026-12-15 | Owner | Do it right, even if it takes longer. Build foundations before the features that depend on them and give temporary code a replacement condition. Don't bend the plan toward an arbitrary milestone. |
| 2026-12-15 | Owner | Keep a modular monolithic Rust kernel with drivers inside. Preserve useful behavior while replacing temporary code incrementally. |
| 2026-12-15 | Owner-approved | Native handles, explicit spawn and a Rust library first. Enable source ports without promising Linux binary compatibility. The owner delegated this choice and approved the result. |
| 2026-12-15 | Owner | Reading the Dell SSD is allowed. Writes and erasure need approval at the time. |
| 2026-12-15 | Owner-approved | Prove isolated programs before physical storage. Use rights from the first handles and share event semantics across applications and drivers. |
| 2026-12-15 | Owner-approved | Keep storage replaceable and plan recovery and rollback before installation so upgrades can preserve work. |
| 2026-12-15 | Owner | Make RealOS fast, responsive and efficient. Measure for a purpose, such as catching a regression or investigating something that feels sluggish. Don't spend development time chasing arbitrary benchmark numbers. |
| 2026-12-15 | Owner | Step 9's experimental user-space editor validates the architecture. Where practical it evolves into the everyday editor of step 13 instead of being rewritten. |
| 2026-12-15 | Interim | Keep third-party code permissive pending a project license. |
| 2026-12-15 | Proposed | Use Limine for secondary CPU startup after validating the handoff. Validated in QEMU on 2026-12-16 with one to 14 CPUs. Adopt once the Dell starts its CPUs. The owner's b0053 report on 2026-12-16 says every selftest check passed, including CPU startup. |
| 2026-12-16 | Proposed | Ask Limine to enable x2APIC, so firmware that locks x2APIC can still boot. QEMU now runs x2APIC, and xAPIC keeps a test of its own. |
| 2026-12-16 | Proposed | Release other CPUs before clock calibration so they halt in RealOS instead of polling in Limine. The hardware report and the PIC shell leave them parked. |
| 2026-12-16 | Owner-approved | Stop kernel threads cooperatively. Only the thread that started one may ask it to stop. The thread returns and drops what it holds, and its owner waits a bounded time. The owner asked that the design also cancel blocked threads, clean up when an owning thread exits and lead to safe forced termination of protected programs. A stop request now ends the thread's waits, and an exiting thread stops the threads it owns. Forced termination reuses the request at the user boundary, where no kernel state is half-changed. See [ownership, stopping and cancellation](DESIGN.md#ownership-stopping-and-cancellation). |
| 2026-12-16 | Owner-approved | Run interactive wakeups first and give busy threads 10 ms turns, as an interim policy. 10 ms is neither permanent nor a performance target, and `Core::start` takes it as a parameter. The owner asked that a frequently waking thread never deprive continuously runnable threads of meaningful progress, with a regression test before or alongside multicore scheduling. Shares by virtual time with bounded wake credit meet that. The guarantee is stated in the [scheduling policy](DESIGN.md#scheduling-policy). |
| 2026-12-16 | Owner | In the long run, balance responsiveness, fairness, throughput and power efficiency in the scheduler. No elaborate algorithm is needed yet, but today's design must leave room to improve the policy without a major rewrite. |
| 2026-12-15 | Proposed | Use FAT32 for EFI and evaluate a native copy-on-write filesystem alongside existing options for data. |
| 2026-12-15 | Proposed | Port an existing AML interpreter to limit firmware maintenance. |

## Open questions

- Which project license and AML interpreter fit the project?
- Which disk format, recovery tools and boot selection mechanism should ship?
- Which first software ports merit a C library or Rust `std` target?
- Which devices need IOMMU isolation first? When should networking, audio
  and GPU acceleration join the roadmap?
