# RealOS roadmap

**Next task — a CPU check and a nanosecond clock (v0.3.0, step 1).**

This plan builds the foundations of the system described in the
[architecture](ARCHITECTURE.md): time, every CPU core, threads, interrupt-driven
drivers, programs, real filesystems and then a desktop. Each step still gives
the owner something to try. The next milestone is planned in detail. Later
milestones name their goals and dependencies and are refined when they come
up.

## Where RealOS stands

**v0.2.0 is complete.** In QEMU, the owner can write a note, turn off the
virtual machine, start it again and read the same note. On the Dell, the
owner confirmed `reboot` and reported that `shutdown` powered it off. Read-only
drive support is done in QEMU: `make drive-run` lists a virtual drive's
partitions without writing to it.

RealOS boots through UEFI and Limine to a shell built into the kernel. The
[README](../README.md) lists the commands that work today. Documents of up
to 1 MiB live in [directories](DESIGN.md#directories-and-paths) in RAM. In
QEMU, a virtual NVMe [data disk](DESIGN.md#data-disk) keeps them across a
power-off. On the Dell, files last for one boot. The kernel runs on one CPU,
with no threads or user programs. The [architecture](ARCHITECTURE.md#what-todays-code-becomes)
lists which parts of today's code stay, which evolve and which are stopgaps.
The [Dell baseline](DESIGN.md#hardware-record) is `v0.1.1-b0003`.

## How this plan works

- **Foundations first.** A step builds on the architecture or is labeled a
  stopgap in the architecture's table, with the step that replaces it.
- **Something to try.** Each step ends with something the owner can see or
  do, in QEMU or on the Dell, and checks someone else can rerun.
- **Small steps.** Each step is demonstrated and tested on its own. A
  step may take several commits.
- **Open to change.** An owner request or a dependency found along the way
  can reorder the plan. Record major choices in [DESIGN.md](DESIGN.md) and
  architectural ones in the [architecture's decision log](ARCHITECTURE.md#decision-log).

## Milestones

| Milestone | Steps | The owner can try |
| --- | --- | --- |
| **v0.3.0 Time and cores** | 1-3 | Accurate time, a CPU that sleeps until it is needed, and every core running |
| v0.4.0 Threads | 4-5 | Busy background work while the shell stays responsive, and a latency measurement |
| v0.5.0 Devices | 6-8 | A device list, interrupt-driven NVMe and the Dell's SSD listed read-only |
| v0.6.0 Programs | 9-12 | Programs in their own memory, a crash that leaves the system running, and the shell as a program |
| v0.7.0 Storage | 13-15 | A real filesystem and FAT32 |
| v0.8.0 Installation | 16-17 | The Dell starting from its SSD and keeping files |
| v0.9.0 Platform and input | 18-20 | Battery and lid, USB keyboards and mice, the touchpad |
| v1.0.0 Desktop | 21-22 | Windows, a pointer and several programs on screen |

Milestones 7, 8 and 9 depend on milestone 6 but not much on each other. They
can be reordered if the owner prefers.

## Next task

**Step 1: a CPU check and a nanosecond clock.** This replaces the
[time stopgap](ARCHITECTURE.md#what-todays-code-becomes): PIT ticks at
100 Hz, and waits that count ticks or assume a CPU of at most 10 GHz. Every
later step uses the clock: deadlines, the scheduler, timeouts and latency
measurement.

**What the owner can try.** `cpu` and the hardware check show the required
features, the optional features in use, and the clock's frequency and where
it came from. `uptime` shows milliseconds. The hardware check still works
before the keyboard and timer start.

**Where to begin**

1. Add `src/clock.rs` with host tests. It converts TSC cycles to
   nanoseconds with a fixed-point multiplier and shift, which cannot
   overflow in years of uptime. It picks a frequency from CPUID leaves 15h
   and 16h the way Linux's `native_calibrate_tsc` does, including leaves
   that report zero. It also derives a frequency from paired readings
   against a reference timer.
2. Collect the CPU checks in one place. `diagnostics::cpu` in
   [kernel/diagnostics.rs](../kernel/diagnostics.rs) already reads CPUID
   for display. Decode the feature bits in `src/` so the host tests cover
   them. Missing required features (long mode, NX, write protection, a TSC,
   a local APIC) end the boot with a clear message naming them. Optional
   ones (invariant TSC, x2APIC, TSC deadline, PCID, SMEP, SMAP, FSGSBASE,
   XSAVE) are reported.
3. Calibrate. Use CPUID's value when it is given. Measure against the HPET,
   found through the ACPI HPET table, or else by polling PIT channel 2,
   which needs no interrupts. Report a disagreement over 1% and use the
   measurement. Calibration runs before interrupts, so the hardware check
   can use the clock.
4. Replace `hardware::wait(ticks, ..)` with waits on a deadline in
   nanoseconds. Callers are in [kernel/power.rs](../kernel/power.rs) and
   [kernel/disk.rs](../kernel/disk.rs). `uptime` in
   [kernel/main.rs](../kernel/main.rs) and `flight` in
   [kernel/flight.rs](../kernel/flight.rs) read the clock. The PIT keeps
   waking the idle CPU until step 2 replaces it.

**Decisions to record in DESIGN.md**

- How the frequency was chosen and the tolerance used.
- How to treat a TSC not marked invariant. The Dell's is marked, but QEMU
  11.1.4's TCG emulator cannot set the flag, so the QEMU suites run without
  it. Using the TSC anyway with a note in the report, or falling back to
  the HPET, are the obvious options.
- What the Dell reported, once it is tested.

**Acceptance checks**

- Host tests cover the conversion at 0.4 to 10 GHz over ten years of
  uptime, frequency selection from real and missing CPUID values, and
  calibration from noisy readings.
- `make smoke` compares `uptime` with the host clock and the CMOS clock
  over several seconds. The crash and USB suites pass, including the report
  that stops before keyboard and timer setup.
- On the Dell, at the next hardware session, the hardware check shows the
  clock's frequency and source. Record them in the hardware record.

## v0.3.0 Time and cores

1. **A CPU check and a nanosecond clock.** The [next task](#next-task).
2. **Deadline timers.** Each CPU's local APIC timer fires at the next
   deadline, in TSC-deadline mode when available and one-shot mode
   otherwise. The periodic PIT interrupt and `hardware::ticks` go away. An
   idle CPU sleeps until its next deadline or an interrupt. *Try:* `cpu`
   shows wakeups per second, near zero while idle, and `flight` keeps an
   even frame rate. Decide what the legacy PIC diagnostic mode keeps.
3. **Every core.** Each CPU gets a per-CPU area reached through the GS
   base, its own GDT, TSS, interrupt stacks and timer. A spinlock type
   disables interrupts while held, and `static mut` stays only in code
   that runs before the other CPUs start. Limine's multiprocessor request
   starts the other CPUs, which idle until there is work. A crash stops the
   other CPUs with an inter-processor interrupt and names the CPU that
   failed. *Try:* the hardware check and `cpu` list every CPU. The Dell
   should show eight. The QEMU suites run with one and with four CPUs.

## v0.4.0 Threads

4. **Kernel threads and a scheduler.** Threads with guarded stacks,
   context switches, per-CPU run queues, preemption by the deadline timer,
   wait queues, sleeping locks and sleeping until a deadline. *Try:* `spin 8`
   starts eight busy threads, `threads` shows them spread across the CPUs
   and the shell stays responsive. `stop` ends them.
5. **Interrupts wake threads.** The keyboard interrupt queues input and
   wakes the console thread. The shell and console run as a kernel thread.
   Build the latency benchmark described in the
   [design notes](DESIGN.md#kernel-boundaries): input to the last
   framebuffer write, idle and under `spin` load. *Try:* the benchmark's
   report, in QEMU and on the Dell.

## v0.5.0 Devices

6. **PCI Express and message-signaled interrupts.** Configuration through
   ECAM, found in the ACPI MCFG table, with the legacy ports kept for
   QEMU's i440fx. Capability lists, MSI and MSI-X, and a per-CPU vector
   allocator. *Try:* `pci` lists devices, their classes and interrupt modes.
7. **The driver model.** A device registry fed by PCI and the ACPI tables.
   Drivers match by class, vendor and device, or ACPI hardware ID, and can
   probe, start, stop, suspend and resume. They offer class interfaces,
   such as block and input devices. The i8042 and NVMe drivers move onto
   it. *Try:* `devices` lists every device and its driver, including
   devices with none.
8. **A block layer and interrupt-driven NVMe.** MSI-X, an I/O queue pair
   per CPU and asynchronous requests. Threads sleep while they wait. The
   data disk rides on the block layer. Any controller other than QEMU's data
   disk is read-only, enforced by `nvme::permitted`. *Try:* on the Dell,
   the hardware check and `disk` list the SSD's model, capacity and
   partitions as `read-only`, and a read benchmark reports throughput.
   Never show the drive's serial number. Show the Host Memory Buffer size
   the drive requests, and leave the buffer disabled. The
   [read-only drive notes](DESIGN.md#decisions-for-the-dells-ssd) carry
   the details. If the Dell's Linux is still installed, compare the list
   with `sudo fdisk -l /dev/nvme0n1` there.

## v0.6.0 Programs

9. **The virtual file system.** Mount points, nodes and open files inside
   the kernel. Today's file tree becomes a RAM filesystem, and the data-disk
   store backs it in QEMU until step 15. [src/path.rs](../src/path.rs)
   keeps parsing paths. *Try:* the shell behaves as before and `mounts`
   lists what is mounted.
10. **User mode.** User address spaces, ring 3, SYSCALL entry, SMEP and
    SMAP, checked copies to and from user memory, and saved FPU and vector
    state per thread with XSAVE. The first program arrives as a Limine
    module. *Try:* `run hello` prints a greeting. `run crash` shows a
    report naming the program, and the shell carries on.
11. **The system interface.** Handles, spawn, wait and exit status, files
    and directories through handles, pipes and a console device, as the
    [architecture](ARCHITECTURE.md#programs-and-the-system-interface)
    describes. The `realos-user` library wraps them for Rust programs.
    *Try:* a program lists a directory, and two programs connected by a
    pipe.
12. **The shell and editor become programs.** The kernel keeps a small
    recovery console, reached with a key combination. A key ends a stuck
    program. *Try:* the familiar shell, now as a program, and the recovery
    console after ending it.

## v0.7.0 Storage

13. **A page cache.** File reads and writes go through cached pages on
    block devices. *Try:* reading a large file a second time is faster.
14. **FAT32.** Read, then write, for the EFI system partition and later
    USB sticks. *Try:* `make drive-run` lists the files on the USB image's
    EFI partition, and the Dell lists those on its SSD's EFI partition,
    read-only.
15. **The RealOS filesystem.** A design note comes first. The architecture
    proposes copy-on-write with checksums, so a save never overwrites live
    data. It replaces the data disk's snapshot format. If the owner has
    QEMU notes worth keeping, offer a one-time copy. Pass the cold-boot test
    with power cut at every write. *Try:* thousands of files of any size
    in QEMU, kept across power-offs.

## v0.8.0 Installation

The Dell is dedicated to RealOS, and nothing on its SSD needs to be kept.
Reading the SSD is allowed. Writing or erasing it waits for the owner's
go-ahead, given at the time.

16. **Install in QEMU.** An installer writes a GPT, an EFI partition holding
    Limine and the kernel, and a RealOS partition onto an emulated disk
    shaped like the Dell's. The running build copies its own kernel, which
    Limine provides, and Limine's files, passed as modules, so it needs no
    USB storage driver. *Try:* a QEMU machine starts from its disk after
    installation.
17. **Install on the Dell,** when the owner says so. Collect any hardware
    data that needs the Dell's Linux first. Later builds install from a USB
    stick the same way. *Try:* the Dell starts without the stick and keeps
    notes across power-offs.

If the owner wants the Dell to start from its SSD sooner, its Linux can copy
Limine and a RealOS kernel onto the existing EFI partition. RealOS changes
nothing there and files still last for one boot.

## v0.9.0 Platform and input

18. **An AML interpreter.** Port ACPICA or uACPI, with Clang added to the
    build. This needs the [project license](ARCHITECTURE.md#licensing) to be
    settled first. It replaces the `\_S5` reader. *Try:* the power button,
    the lid and the battery level.
19. **USB.** xHCI, then HID keyboards and mice, then mass storage. *Try:* a
    USB keyboard and mouse in QEMU and on the Dell, and reading a USB stick.
20. **The Dell's touchpad.** The LPSS I2C controller, its GPIO interrupt
    and HID over I2C. *Try:* the pointer follows the touchpad.

## v1.0.0 Desktop

21. **Graphics for programs.** The framebuffer and shared-memory buffers
    as devices a program can use. Font rendering moves into a user library.
22. **The compositor.** Windows, focus, a pointer and input routing, as
    described in the [architecture](ARCHITECTURE.md#graphics-and-input).
    *Try:* edit a note in one window while a star field animates in
    another, and close either without losing the other. The recovery
    console stays reachable.

## Later

Sleep through s2idle, CPU power management, the IOMMU, Ethernet, then
Wi-Fi, audio, GPU acceleration and a port of Rust's standard library.

**Learnux, RealOS explaining itself.** The owner's idea: a tool inside
RealOS for learning how it works. A split screen shows the running build's
own source code beside commentary on the section in view, with search
across files, symbols and notes. The commentary hasn't been written yet.
It is refreshed when the owner decides, not with every change. "Learnux"
is a working name. It fits naturally as a program after step 12.

Proposed approach, open to revision:

- Keep commentary as plain text files in a `learn/` directory of this
  repository. Anchor each note to a file and a named item, such as `with`
  in `kernel/heap.rs`, not a line number, so notes survive nearby edits.
- Have Make pack the source and the notes into one archive per build and
  load it as a Limine module. The viewer then always shows the code that is
  running, and it needs no disk driver.
- Store a short hash of the code each note describes. A check lists notes
  whose code has changed without failing the build, so refreshing the
  commentary stays a deliberate task.

## Pending hardware session

`v0.2.0-b0026` is the v0.2.0 release. Nothing in it needs a new Dell test.
Read-only drive support runs only in QEMU, so it adds no Dell test either.
If the owner tries it, record the results with the image number and
kernel ID in the [hardware record](DESIGN.md#hardware-record).

Displayed kernel ID `61831e55829302b5`. This build passed all host tests,
formatting, Clippy and the QEMU smoke, crash and USB suites.

1. Boot the **hardware check** and photograph the `Power off` line. The
   b0023 test did not record it.
2. In the shell, run `edit test.txt`. The title should say `New`. Type a
   line, press Esc twice and check that the shell says `Discarded. test.txt
   was not created.`
3. Run `shutdown` and press Y to confirm the power-off again.

## Completed

### v0.2.0

| Step | What the owner can try | Evidence of completion |
| --- | --- | --- |
| 1. Restart | **Done in QEMU.** `reboot` starts a fresh session. | The smoke test restarts four times through the ACPI register and the i8042 and refuses ACPI without a reset register. The owner confirmed reboot on the Dell. |
| 2. Shutdown | **Done in QEMU.** `shutdown` powers off through ACPI S5. | The smoke test powers off q35 and i440fx from firmware ACPI mode and from legacy mode and checks the guest `SHUTDOWN` event. Host tests cover unsupported and malformed firmware data, named and called operands, and four public Latitude 5420 and 5521 tables. On the Dell, b0022 returned to the shell with an AML error before power-off. The owner reported that b0023 powered the Dell off. |
| 3. Date and time | **Done in QEMU.** `date` reads the CMOS clock. | Host tests cover BCD and binary, 12-hour mode, leap days, the century window and invalid fields. QEMU reads a clock started before a leap-day midnight and compares its progress with `uptime`. The Dell displayed a timestamp. Its time zone remains unknown. |
| 4. Heap | **Done in QEMU.** Notes grow to 1 MiB on the kernel heap. | Host tests cover alignment, exhaustion, reuse, in-place resizing, random operations and failed growth or saves that keep the text. QEMU saves, reopens and frees a 4,590-byte note, and the crash tests hit the heap guard and a failed allocation. The Dell passed guard checks and a 256-frame test. Large notes remain untested there. |
| 5. Files and directories | **Done in QEMU.** `mkdir`, `cd` and `pwd`, and paths for `edit`, `ls`, `cat` and `rm`. | Host tests cover path parsing, name conflicts, removal rules, the entry and depth caps, a canceled edit and exhaustion that leaves the tree intact. QEMU edits a file by path from another directory, checks the refusals and the restart warning's file count, then removes everything. Basic editing, directory creation and removal worked on the Dell in a brief trial. |
| 6. Persistence | **Done in QEMU.** `make disk-run`, then `format`, save a note, `shutdown` and read it after the next boot. | Host tests cut power at every write and flush of a save and cover damaged, foreign, tiny and full disks. The cold-boot test below passes in separate QEMU processes, with injected write errors and damaged saves. Only QEMU's NVMe controller is driven. |
| 7. Editor polish | **Done in QEMU.** The title shows the path and `New`, `Unsaved`, `RAM` or `Disk`. The footer gives each save's result, and a failed disk write names its reason. The shell says when a discard or an unsaved new file left nothing behind. | Smoke reopens, revises and discards edits in RAM and on the data disk, checks every close message and the title states beside a long path, and confirms that a discarded draft never reaches RAM or the disk. Owner review of the wording on the Dell remains welcome. |

**Cold-boot test.** `make smoke` runs it on a disposable 64 MiB NVMe image
in a temporary directory under `target/`. A recognizable multiline entry is
saved, the VM shuts down, and a new QEMU process reads it back exactly. A
revision, a discarded edit, a session where every write fails and one
where only the header writes fail each leave the last successful contents
intact. Disks holding unknown data stay byte-for-byte unchanged. Step 15
reruns this test on the RealOS filesystem.

### Read-only drives

Done in QEMU after v0.2.0. The NVMe driver has a
[read-only mode](DESIGN.md#read-only-drives) enforced at command
submission, and `disk` lists GPT partitions at 512 and 4,096 bytes per
sector. `make smoke` checks four drives byte for byte. Step 8 brings the
same listing to the Dell's SSD.

## Maintaining this plan

After each step, move observed behavior into the README and record
hardware results with their exact build in the design notes. Replace the
next task above with the first unfinished step, its entry points and a
test someone else can run without the original chat. Detail the next
milestone's steps when the current one ends, and update the architecture
when a step changes it.
