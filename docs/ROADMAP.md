# RealOS roadmap

**Next task — [Threads on every CPU](#next-task).**
The first major demonstration is three independent
programs sharing the machine. We should be able to type in the editor,
see stars move and stop a calculation without losing the draft.

## Where RealOS stands

**v0.3 works in QEMU.** The [boot clock](DESIGN.md#clock)
supplies elapsed time for `uptime`, animation and driver deadlines. `cpu`
explains the selected rate. The local APIC timer [wakes the CPU](DESIGN.md#waiting)
only for a deadline, so an idle prompt arms no timer. `acpi` names the
timer and counts its interrupts. Shared kernel state has an [owner or a
lock](DESIGN.md#sharing). The boot CPU [checks each processor](DESIGN.md#processors)
before admitting it to work. Idle CPUs halt and wake on demand. A
crash reporter sends NMIs to stop the others. `cpus` shows each CPU's
state. The [hardware self-test](DESIGN.md#hardware-self-test) checks
processor startup, timers, memory and keyboard wake in one run. The
owner reported that [b0053 passed on the Dell](#dell-hardware-test),
including the input test.

**v0.4 has begun.** The boot CPU runs [preemptible kernel threads](DESIGN.md#threads)
with guarded stacks. The shell is one of them and blocks while it
waits. Threads share the CPU equally within a [stated bound](DESIGN.md#scheduling-policy),
however often some of them wake, and a key press still preempts busy
work at once. `spin`, `nap` and `park` start test threads, `threads`
lists them and `stop` ends them, including in the middle of a wait.

RealOS boots through UEFI and Limine. The shell,
editor and drivers run on the boot CPU in the kernel. QEMU can save a
note to its data disk, shut down and read it after a cold boot. Later
work added read-only GPT listing in QEMU. The Dell has booted from USB,
restarted and powered off. Its files still live in RAM for one boot.
See the [current commands](../README.md), [physical test record](DESIGN.md#hardware-record)
and [completed steps](#completed).

## How this plan works

The [architecture](ARCHITECTURE.md) records the intended boundaries and
[what we can reuse](ARCHITECTURE.md#what-todays-code-becomes). Work in
small, demonstrable changes. Preserve an existing test or add a new one
that exposes the reason for each change. Keep the previous working path
until the new one can replace it.

Versions group related work. Follow dependencies and change the order if
an earlier experiment would answer an important question. Later steps are
planning guidance. Their presence here does not approve a disk format,
freeze a system call interface or set a release date.

## Milestones

| Milestone | Steps | What the owner can try |
| --- | --- | --- |
| [v0.3 Foundations](#v030-time-and-multiple-cores) | 1–4 | Inspect the clock, watch an animation with no keyboard input and see each CPU do work. |
| [v0.4 Scheduling](#v040-scheduling-and-events) | 5–6 | Run background jobs while typing and cancel a blocked job. |
| [v0.5 Applications](#v050-protected-programs) | 7–9 | Run three protected programs and crash one while the others keep working. |
| [v0.6 Interfaces](#v060-communication-files-and-drivers) | 10–13 | Connect programs, draw into a shared surface and run the shell and editor outside the kernel. |
| [v0.7 Storage](#v070-storage) | 14–17 | Inspect the Dell SSD read-only and recover saves on a disposable disk. |
| [v0.8 Installation](#v080-installation-and-recovery) | 18–20 | Install, try an update and recover the previous system with files intact. |
| [v0.9 Platform](#v090-platform-and-input) | 21–23 | Try battery and lid reporting, USB input and the touchpad. |
| [v1.0 Desktop](#v100-desktop) | 24–25 | Use independent windows and recover from a compositor failure. |

The bootloader can supply programs before physical storage works.
Graphics experiments need surfaces and input. They can proceed without an
installer, a native filesystem or an accelerated GPU. Platform work can
start as soon as the relevant driver interfaces exist.

## Next task

**Step 5b. Threads on every CPU.** [Step 5a](#threads-on-one-cpu) runs
preemptible threads on the boot CPU. Each other CPU still takes one
short job at a time from its [mailbox](../src/mailbox.rs). Let every
online CPU schedule threads, and move threads between them.

- Start each other CPU's scheduler from its idle loop, with its own idle
  thread, once its timer works. Give `spawn` a CPU, or let it choose
  the least busy one. `threads` already shows each thread's CPU.
- Wake a thread on another CPU through that CPU's run queue, doorbell
  and wake IPI. `threads::wake` already does this, untested. Keep the
  boot CPU's tickless idle and add the same check on other CPUs.
- Replace the mailbox. Startup checks and `cpus test` can run as threads
  placed on each CPU, with a joiner instead of tickets. Keep the
  checks' evidence and their bounded waits.
- Decide what a [clock disagreement](DESIGN.md#clock-agreement) means
  before a thread with a deadline moves: correct offsets, or keep such
  threads on their CPU. Record the choice in the decision log.
- Balance load: an idle CPU takes a ready thread from a busy one. A
  thread may run on only one CPU, and its saved registers must be
  complete before another CPU loads them. A moved thread keeps its
  virtual time's distance from the floor, so moving neither earns nor
  loses credit.
- Keep the [fairness guarantee](DESIGN.md#scheduling-policy) on each
  CPU and state what balancing adds across CPUs. Update the decision log
  if the policy changes.

**Evidence.** The shell keeps responding while busy threads run on
several CPUs. Every runnable thread makes progress, with more threads
than CPUs. The fairness check passes with `nap` and `spin` threads
spread over several CPUs: a thread that wakes often gets no more than
its share anywhere. A thread with an active deadline moves to another
CPU and still wakes on time. Stopping threads on other CPUs, including
parked ones, releases their stacks and memory. Repeat the typing check
from the [single-CPU clock](#single-cpu-clock) while every CPU is busy.
Idle CPUs still arm no timer. Run the [full suites](../AGENTS.md#verify-the-change).

## v0.3.0 Time and multiple cores

1. **Clock.** [Done in QEMU](#single-cpu-clock). Compare elapsed time
   with the firmware clock through idle in `selftest`.
2. **Deadline timers.** [Done in QEMU](#deadline-timers). Check timer
   delivery and idle interrupt counts in `selftest`.
3. **Make sharing safe.** [Done in QEMU](#safe-sharing). Step 4 runs
   the same rules on several CPUs.
4. **Bring up processors.** [Done in QEMU](#processors). The
   [Dell hardware test](#dell-hardware-test) covers steps 1–4.

## v0.4.0 Scheduling and events

5. **Threads.** Switch guarded kernel stacks, preempt a busy job, block
   and resume threads and distribute runnable work. Start on one CPU so
   extra cores cannot hide starvation. Try `spin`, `nap`, `park`,
   `threads` and `stop`. Confirm the shell and workers all make progress,
   a thread that wakes often cannot starve busy ones and stopped threads
   release their resources. Test migration with active deadlines.
   [One CPU done in QEMU](#threads-on-one-cpu). [Every CPU](#next-task)
   is next.
6. **Waits.** Wake the console thread from keyboard input. Support a wait
   on several events with a deadline. Race input against sleep, timeout
   and cancellation. Verify no missing keys, duplicate delivery or stale
   waiters. Replay the earlier typing scenario while jobs are busy.
   Investigate repeatable pauses, including the slowest interactions.

## v0.5.0 Protected programs

7. **Run the first program.** Load a static ELF64 from a Limine module.
   Preserve or copy the module before replacing loader mappings. Provide
   a separate address space, checked system call entry and return, thread
   state preservation and a console handle with limited rights. Run
   `hello` and `crash`. Bad images and invalid pointers must leave the
   shell usable. Exercise both supported and fallback CPU features.
8. **Launch and collect programs.** Add explicit spawn, handle rights,
   arguments, wait, exit status and cleanup. Provide a small Rust library
   and a reproducible example build with symbols. Deny unauthorized
   handles. Exercise a stale handle, a child exiting during a wait and
   repeated spawn and exit with no leaked resources.
9. **Try three programs.** An experimental user-space editor validates the
   architecture. It reuses the kernel editor's line editing and in-memory
   draft. Beside it run a background calculation and `flight` drawing into
   a bounded preview surface. The console still owns display and input. Run them together on one CPU and
   several. Crash the calculation, collect its report, keep typing in the
   intact draft and verify that the preview advances. Restart the worker.
   No persistent volume or complete window system is required. Where
   practical, the experimental editor grows into step 13's everyday
   editor rather than being rewritten.

## v0.6.0 Communication, files and drivers

10. **Interprocess communication and shared surfaces.** Connect two
    programs with a pipe. Add
    bounded channels, checked transfer of handles, notifications and
    shared memory. Use the same wait rules as the scheduler. Present
    the preview through shared buffers and return them for reuse.
    Close a peer mid-frame and verify cleanup and continued interaction.
11. **Virtual filesystem.** Introduce mounts, open files, byte-oriented
    reads and writes, per-process working directories and explicit save
    semantics. Adapt the RAM tree and QEMU snapshots behind these
    interfaces. Keep each backend's limits local. Test binary files in
    RAM, two processes resolving the same relative name differently,
    failed saves, cancellation and the existing QEMU cold boot.
12. **Driver interfaces.** Define discovery, matching, resource claims,
    interrupts and safe teardown around existing devices. Move keyboard
    decoding behind input events. Use the existing polled NVMe driver to
    exercise the block interface. Test missing devices, refusal of writes
    on read-only drives and removal with a waiting caller.
13. **Everyday programs.** Complete the move of the everyday shell and
    editor into user space, growing step 9's experimental editor where
    practical. Reuse line editing and document logic. Keep the familiar keys, storage
    labels, error messages and discard behavior. End a stuck shell and
    reach the recovery console. Build an example outside the kernel tree
    using the [application development kit](ARCHITECTURE.md#application-development-and-portability).
    Use a small library port to identify missing APIs.

## v0.7.0 Storage

14. **PCI Express and DMA.** Add ECAM from MCFG, capability discovery,
    MSI and MSI-X, vector allocation and device-visible DMA mappings.
    Show the chosen driver and interrupt mode. Test limited resources,
    alternate PCI access and a controller with fewer queues than CPUs.
15. **Asynchronous block I/O.** Move NVMe onto completion interrupts.
    Exercise concurrent reads, timeout, reset and flush on virtual drives.
    Retain buffers while the device might still access them. Keep
    `nvme::permitted` enforcement. Only the dedicated QEMU data disk
    accepts writes at this stage. Verify other disk images byte for byte.

    **First physical read.** In the normal shell, show the Dell SSD's
    model, capacity, GPT partitions and requested Host Memory Buffer
    size with `disk`. Label the drive read-only, leave HMB disabled and
    omit the serial number. Compare the partition list with the existing
    system if available. Keep the early hardware report independent of
    controller initialization. See the [SSD notes](DESIGN.md#decisions-for-the-dells-ssd).
16. **Choose and test persistent storage.** Compare existing formats
    with a native checksummed copy-on-write design. Record why the
    chosen backend fits our recovery, tooling and maintenance needs.
    Reuse the [cold-boot test](#v020) and interrupt writes and flushes
    at each boundary on disposable images. Cover damaged metadata,
    full disks, binary content, large files and failed replacements.
    Test dirty-page writeback and memory reclamation if adding a cache.
    Keep snapshots as a test backend and offer a way to copy old notes.
17. **EFI files.** Read FAT32, then test writes on disposable images.
    List the boot files, reject malformed volumes and keep all physical
    access read-only. Validate the chosen disk layout against recovery
    and rollback before the installer depends on it.

## v0.8.0 Installation and recovery

18. **Install on a virtual disk.** On an explicitly selected disposable
    image, create GPT, an EFI partition, space for two matching system
    builds and storage for personal files. Supply installer assets as
    Limine modules. Boot without the original image. Keep an independent
    recovery USB that can inspect and repair a failed installation.
19. **Upgrade and roll back in QEMU.** Write a recognizable note. Stage
    and verify a new build, simulate an interrupted update and try a
    kernel that fails before the desktop. Check manual boot selection
    and automatic fallback for an unconfirmed trial. Recover the previous
    kernel and its programs. Verify the note byte for byte after rollback
    and after a successful upgrade. Also boot recovery with the installed
    system unreadable.
20. **Install on the Dell when authorized.** The owner dedicated this
    laptop to RealOS. Record any remaining Linux hardware information
    before the first installation. Identify the exact drive, explain the
    intended writes and obtain the owner's approval at that time. Boot
    from the SSD without the stick. Verify persistence, recovery boot
    and selection of a previous working build. An upgrade preserves files.

**Optional: start the Dell from its SSD sooner.** If the owner wants this
convenience before step 20, the Dell's Linux can copy Limine and a numbered
RealOS build onto the SSD's existing EFI partition and add a firmware boot
entry. The owner runs those commands from Linux. RealOS still writes
nothing to the SSD, files still last for one boot, and the USB stick stays
the recovery path. This is not a milestone. Don't divert development
toward it.

## v0.9.0 Platform and input

21. **Firmware.** Evaluate ACPICA and uACPI, licensing, build requirements
    and integration costs. Exercise battery level, lid and power button
    events. Keep the limited AML reader until its replacement preserves
    shutdown on the Dell and in QEMU.
22. **USB.** Add xHCI, then HID keyboards and mice. Unplug a device while
    a program waits for input and reconnect it. Read removable storage
    through the same block and FAT32 interfaces. Once removable writes
    are reliable, let the owner [save logs and test reports to a USB
    stick](DESIGN.md#saving-reports-to-a-usb-stick). Test recovery of
    crash records separately, including interrupted writes and unplugging.
23. **Touchpad.** Bring up the Dell's LPSS I2C controller, GPIO interrupt
    and HID over I2C. The same application should accept pointer events
    from a USB mouse and the touchpad.

## v1.0.0 Desktop

24. **Composition.** Give the user-space compositor display ownership,
    input routing, focus and frame scheduling. Build on the earlier
    shared surfaces. Add adjustable scaling, Unicode text and efficient
    redraws. Keep the readable default and test different resolutions.
25. **Use the desktop.** Edit a note in one window while the star field
    animates in another. Switch focus, close either, save and reopen.
    Force a compositor failure and regain the console. Restart the
    desktop without rebooting. Keep a recovery path independent of it.

## Later

Consider s2idle, CPU power management, IOMMU isolation, Ethernet, Wi-Fi,
audio and GPU acceleration as real workloads call for them. Evaluate Rust
`std` and C library support against the programs we want to bring over.

**Learnux, RealOS explaining itself.** The owner wants a tool inside
RealOS for learning how it works. A split screen shows the running build's
own source code beside commentary on the section in view, with search
across files, symbols and notes. The commentary hasn't been written yet.
It is refreshed when the owner decides, not with every change. "Learnux"
is a working name. It can use the program and file interfaces from v0.6.

The following approach is provisional.

- Keep commentary as plain text files in a `learn/` directory of this
  repository. Anchor each note to a file and a named item, such as `with`
  in `kernel/heap.rs`, so notes survive nearby edits.
- Have Make pack the source and the notes into one archive per build and
  load it as a Limine module. The viewer then always shows the code that is
  running, and it needs no disk driver.
- Store a short hash of the code each note describes. A check lists notes
  whose code has changed without failing the build, so refreshing the
  commentary stays a deliberate task.

## Dell hardware test

The owner reported that all tests passed on the Latitude 5520, including
input, for `v0.2.1-b0053`. See the [hardware record](DESIGN.md#hardware-record)
for the build ID and evidence. The next task is [threads on every CPU](#next-task).

**Pending: threads on `v0.2.1-b0063`**, displayed kernel ID
`adab104d4baf8399`. It adds [threads on the boot CPU](#threads-on-one-cpu)
that share it fairly and can be stopped while they wait, and it passed
every QEMU suite. It replaces `b0058`, whose woken threads could take
most of the CPU. On the Dell, choose **RealOS shell** and try:

1. `spin 1` and `nap 1`, wait about five seconds, then `threads`. Both
   should have growing `Work`, and their `CPU time` should be close:
   the smaller at least half the larger.
2. Type a long `echo` line quickly, then run `flight` for a few seconds
   and press Esc. Typing and the stars should feel as smooth as before.
3. `threads` again. Photograph this screen.
4. `park 1`, then `threads`. The park thread should be `waiting`.
   `stop all` should print `Stopped 3 threads.` at once. Then run
   `selftest` as below and photograph the totals.

Report anything that feels slower than b0053, any missed key and the
build label on screen.

### Repeating the test

1. Boot the USB stick with F12. On the RealOS menu, press Down once and
   Enter within five seconds for **RealOS shell**. The default hardware
   check stops before the shell and runs on just the boot CPU.
2. Type `selftest` and press Enter. When prompted, wait about five seconds
   without typing, then press Space once. No stopwatch is needed.
3. Photograph the results from the build ID through the totals, including
   any failures or skips. Press Esc to return to the shell.

On the normal multicore path with a working firmware clock, expect
`11 passed    0 failed    0 skipped`. A stuck test, an unexpected skip
or an incomplete boot is useful evidence too. Capture the last visible
screen and the menu choice. If the normal shell cannot run the test,
try **RealOS shell (legacy PIC)** for comparison. It deliberately skips
multicore coverage, sharing and tickless idle. If Space was too early,
repeat the test and leave a longer pause.

Use `cpus` for individual CPU states, `cpu` for clock calibration details
and `acpi` for timer and routing details when investigating a failure.
If both shells fail, the default **RealOS hardware check** and separate
**RealOS keyboard check** work without the shell. Record actual observations
with the build ID in the [hardware record](DESIGN.md#hardware-record).

## Completed

The v0.2.0 release was `v0.2.0-b0026`, displayed kernel ID
`61831e55829302b5`. It passed host checks and the QEMU smoke, crash and
USB suites. Later development builds have their own numbers and IDs.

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
intact. Disks holding unknown data stay byte-for-byte unchanged. The
[storage milestone](#v070-storage) repeats this test with the proposed
replacement backend before making it the default.

### Threads on one CPU

Step 5a, done in QEMU. The boot CPU runs [preemptible kernel threads](DESIGN.md#threads),
each with a guarded 64 KiB stack in its own window. The shell is a
thread on the boot stack, and its keyboard and deadline waits block it.
An idle thread halts when nothing is ready, so the idle prompt still arms
no timer. Threads share the CPU by virtual time in 10 ms turns. A woken
thread gets at most half a slice of credit, enough for a key press to
preempt busy work but not to take more than its share. Locks hold off
preemption. The thread that starts another owns it and may stop it.
A stop request ends the thread's waits, an exiting thread stops the
threads it owns, and a stopped thread gives back its memory and its
stack slot.

Host tests check the scheduler against a model, including starvation,
lost wakeups and release after exit. Simulations check the stated share
bound against threads that wake every slice, the owner's fairness
regression. QEMU types, flies and runs `cpus test` beside two busy
threads, stops them, and checks heap, frames and slot reuse on one CPU,
eight CPUs and the PIC path. It then checks that a napping thread and a
busy one get similar CPU time and that `stop` ends a parked thread's
wait. Crash tests overflow a thread stack and block while holding a
lock. The Dell has not run threads yet.

### Read-only drives

Done in QEMU after v0.2.0. The NVMe driver has a
[read-only mode](DESIGN.md#read-only-drives) enforced at command
submission, and `disk` lists GPT partitions at 512 and 4,096 bytes per
sector. `make smoke` checks four drives byte for byte. The
[first physical read](#v070-storage) brings the same listing to the Dell's SSD.

### Processors

`v0.2.1-b0048` releases every CPU Limine starts and brings it online. See
[processors](DESIGN.md#processors). Each CPU has its own block, GDT, TSS
and guarded stacks. It halts until the boot CPU posts a job and wakes it
with an IPI. Locks record their holder. The crash reporter stops other
CPUs with NMIs, waits a bounded time and names any that did not stop.
CPUs check that they agree on the TSC. `cpus` reports enabled, started,
online and idle CPUs, and `cpus test` runs the sharing checks on them.
The hardware report and the PIC shell still use one CPU.

The first attempt released CPUs after calibration. Under KVM with eight
virtual CPUs, Limine's spinning CPUs disturbed the HPET and PIT trials
and calibration failed. Releasing them before calibration fixed it, up
to 14 CPUs. The hardware report still leaves them parked, so under KVM
its calibration can still fail and say so. Limine now also enables x2APIC where the processor supports
it, so QEMU runs x2APIC and one smoke guest keeps xAPIC.

Build b0048 passed 153 regular host tests, formatting, Clippy, smoke,
21 crash cases and all USB entries. Smoke brought two, eight and four
xAPIC CPUs online under TCG and eight under KVM. Each did tagged work
after an IPI woke it, and `cpus test` passed. The crash cases stopped
three CPUs after a panic on the boot CPU, on another CPU, after a real
NMI and before calibration. They reported a CPU that ignored its NMI.

The b0051 review found two false passes in the b0048 sharing checks.
A diagnostic guest with an overwritten heap block and a CPU that skipped
clock sampling still reported success. The [revised checks](DESIGN.md#clock-agreement)
require every online CPU's results. Startup uses local elapsed time
and admits a CPU only after timer and tagged wakeup checks succeed.
An unavailable interrupt command register leaves its target offline.

Build b0051 passed 154 regular host tests, formatting, Clippy, smoke,
21 crash cases, four [multicore fault cases](DESIGN.md#evidence-3) and
all USB entries in QEMU. An additional 14-CPU KVM guest ran `cpus test`
three times in one boot. It completed all 3,900 wakeups and reported
7 KiB of live heap before and after each run.

Build b0053 adds `selftest` to the shell. It passed 159 regular host
tests (two optional data replays ignored), formatting, Clippy, smoke,
21 crash cases, four multicore fault cases and all USB entries in
QEMU. The two-CPU emulated shell, eight-CPU KVM shell and eight-CPU USB
shell reported eleven passes. The USB PIC shell reported five passes
and three expected skips. The injected faults each marked the affected
row as failed, including partial startup when both online CPUs passed
the sharing tests. In a one-CPU KVM guest the RTC comparison skipped
a disabled clock and a brief wait, then passed with a longer pause.

A separate 14-CPU KVM guest
completed three consecutive runs with a note in RAM and the night sky
enabled. All 3,900 wakeups succeeded. The note, free frame count and
7 KiB of reported heap use were unchanged after each run.

Step 5 still starts with one CPU. Decide how to handle incomplete clock
checks as well as clock skew before moving threads between CPUs.

### Safe sharing

Every piece of shared kernel state now has an owner or a lock, listed in
[sharing](DESIGN.md#sharing). Spinlocks guard the heap, serial records
and the CMOS and PCI port pairs. With one CPU online, a held lock panics
instead of spinning forever. The first CPU to fail is elected to report
before it uses the shared reporter stack. Any other CPU stops, and the
reporter waits a bounded time for them. A doorbell lets a CPU sleep
until another CPU publishes an event. Step 4's idle CPUs use it to wake for work.

Build `v0.2.1-b0042` passed 147 regular host tests, formatting, Clippy,
smoke, 19 crash cases and all USB entries. The new host tests cover
contention, simultaneous allocations, an interrupt on the same CPU, crash
elections, a CPU that never stops and wakeups between CPUs. The new crash
case shows that a failure after a completed report stops its CPU without
a second report.

### Deadline timers

`v0.2.1-b0040` wakes the CPU with the local APIC timer instead of the
periodic PIT. Waits check the keyboard queue and the clock with interrupts
masked, arm the timer and halt. A wait for a key alone arms nothing. The
TSC deadline is preferred. The one-shot countdown, measured against the
TSC, is the fallback and the QEMU default. The PIC shell keeps the PIT.
See [waiting](DESIGN.md#waiting) for the rules and evidence.

Build b0040 passed 138 regular host tests, formatting, Clippy, smoke,
18 crash cases and all USB entries. Each guest counted no timer
interrupts while the prompt sat idle and 14 or 15 during a short `flight`
check without typing. That held with eight CPUs, without a PIT and with
the TSC deadline under KVM. The ACPI and partition table replays were not
rerun because neither changed. The first full run, b0039, stopped when
Limine ran out of memory in a 128 MiB guest. See the [QEMU
notes](REFERENCES.md#processor-startup-and-timekeeping).

### Single-CPU clock

`v0.2.1-b0034` is the single-CPU reference before deadline timers and
scheduling. The kernel checks CPU features and uses the calibrated TSC
independently of timer interrupts. Host tests cover the clock math and
failure paths. The [smoke suite](../scripts/smoke.py) compares elapsed
time against the host with HPET and with PIT channel 2, and verifies the
animation moves with no key events. The USB and crash suites exercise
missing timers and report a missing TSC.

Build b0034 passed 126 regular host tests, formatting, Clippy, smoke,
17 crash cases and all USB entries. Both optional host replays also ran
with the QEMU DSDT and this build's USB partition table.

To repeat the typing check, use `make smoke` on the same QEMU setup.
Its first guest types and removes a character, revises a command using
history, crosses the input queue boundary and reopens a 4,590-byte note.
Keep the same inputs when adding competing work. Compare lost input,
screen contents and the saved text. Investigate timing if a regression
appears. See [when to measure](DESIGN.md#when-to-measure-performance).

## Maintaining this plan

After each step, move observed behavior into the README and record
hardware results with their exact build in the design notes. Keep the
next task specific enough for someone to start without the original chat.
Give it entry points and a repeatable check. Record new
constraints and their reasons in the [decision log](ARCHITECTURE.md#decision-log).
Keep implementation proposals open until an experiment justifies them.
