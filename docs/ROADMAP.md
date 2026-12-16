# RealOS roadmap

**Next task — read the Dell's SSD, read-only (installation step 2). Ask
the owner before its first Dell test.**

**v0.2.0 is complete.** In QEMU, the owner can write a note, turn off the
virtual machine, start it again and read the same note. On the Dell, the
owner confirmed `reboot` and reported that `shutdown` powered it off. The
next milestone prepares the
[installation on the Dell's SSD](#installing-on-the-dells-ssd), starting
with read-only steps. Step 1 is done in QEMU: `make drive-run` lists a
virtual drive's partitions without writing to it.

## Starting point

The [Dell baseline](DESIGN.md#hardware-record) is `v0.1.1-b0003`.
RealOS boots to an interactive shell in QEMU. The owner has booted it from
USB on the Latitude 5520 several times. The [README](../README.md) lists
the commands that work today. `reboot` [restarts](DESIGN.md#restart) and
`shutdown` [powers off](DESIGN.md#power-off) the Dell after a confirmation.
`date` reads the [firmware clock](DESIGN.md#date-and-time). Documents of up
to 1 MiB live on the [kernel heap](DESIGN.md#kernel-heap), in
[directories](DESIGN.md#directories-and-paths) navigated with paths. In
QEMU, a virtual NVMe [data disk](DESIGN.md#data-disk) keeps them across a
power-off. On the Dell, files stay in RAM for one boot. There is no user
process yet. USB boot uses UEFI and Limine. Native USB storage is a
separate future driver project.

The order below is a working plan. A new owner request or an engineering
dependency can change it. Keep each step small enough to demonstrate and
test independently. Record major choices in [DESIGN.md](DESIGN.md).

## Next task

Installation step 2: list the Dell SSD's model, capacity and partitions
without writing to it. Step 1 built the reader and the read-only driver
mode in QEMU. See [Read-only drives](DESIGN.md#read-only-drives).

**Ask the owner first.** AGENTS.md says to leave the internal SSD alone.
This step resets the SSD's controller and reads it for the first time.
That is read-only but still a change of scope. Agree on it before
delivering a build that touches the SSD. Erasing it remains a separate,
later decision.

**Where to begin**

1. In [kernel/disk.rs](../kernel/disk.rs), widen the `ALLOWED` interlock.
   QEMU's controller may still become the data disk. Any other NVMe
   controller starts with write permission withheld, whatever its serial.
   Put that rule in `src/nvme.rs` beside `permitted`, with a host test.
   `nvme::permitted` stays the single enforcement point.
2. Read HMPRE and HMMIN from Identify Controller (bytes 272-279, in 4 KiB
   units) and show them in `disk`. Never enable the buffer.
3. Show the drive in `disk` and in the hardware check. Show the model and
   never the serial number, which identifies the machine. The hardware
   check runs after paging and the heap but before the timer, so read the
   [timeout note](DESIGN.md#decisions-for-the-dells-ssd). Keep its existing
   lines, including `Stopped before keyboard and timer setup`.

**Decisions to record in DESIGN.md**

- Whether the shell starts the SSD at every boot, as it does QEMU's
  drives, or only when `disk` runs.
- What the Dell reported: model, sector size, MDTS and the requested Host
  Memory Buffer. Record no serial numbers.

**Acceptance checks**

- Host tests show that only QEMU's controller with the data disk's serial
  can be written.
- `make smoke` passes unchanged. QEMU cannot emulate another vendor, so the
  host test carries that rule.
- On the Dell, the hardware check and `disk` list the SSD's partitions and
  say `read-only`. If the Dell's Linux is still installed, compare the list
  with `sudo fdisk -l /dev/nvme0n1` there before any erasure. Linux should
  still boot afterwards.
- Run the [existing checks](../AGENTS.md#verify-the-change) and deliver a
  numbered USB build.

## Pending hardware session

`v0.2.0-b0026` is the v0.2.0 release. Nothing in it needs a new Dell test.
Installation step 1 runs only in QEMU, so it adds no Dell test either.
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

## v0.2.0 steps

| Step | What the owner can try | Evidence of completion |
| --- | --- | --- |
| 1. Restart | **Done in QEMU.** `reboot` starts a fresh session. | The smoke test restarts four times through the ACPI register and the i8042 and refuses ACPI without a reset register. The owner confirmed reboot on the Dell. |
| 2. Shutdown | **Done in QEMU.** `shutdown` powers off through ACPI S5. | The smoke test powers off q35 and i440fx from firmware ACPI mode and from legacy mode and checks the guest `SHUTDOWN` event. Host tests cover unsupported and malformed firmware data, named and called operands, and four public Latitude 5420 and 5521 tables. On the Dell, b0022 returned to the shell with an AML error before power-off. The owner reported that b0023 powered the Dell off. |
| 3. Date and time | **Done in QEMU.** `date` reads the CMOS clock. | Host tests cover BCD and binary, 12-hour mode, leap days, the century window and invalid fields. QEMU reads a clock started before a leap-day midnight and compares its progress with `uptime`. The Dell displayed a timestamp. Its time zone remains unknown. |
| 4. Heap | **Done in QEMU.** Notes grow to 1 MiB on the kernel heap. | Host tests cover alignment, exhaustion, reuse, in-place resizing, random operations and failed growth or saves that keep the text. QEMU saves, reopens and frees a 4,590-byte note, and the crash tests hit the heap guard and a failed allocation. The Dell passed guard checks and a 256-frame test. Large notes remain untested there. |
| 5. Files and directories | **Done in QEMU.** `mkdir`, `cd` and `pwd`, and paths for `edit`, `ls`, `cat` and `rm`. | Host tests cover path parsing, name conflicts, removal rules, the entry and depth caps, a canceled edit and exhaustion that leaves the tree intact. QEMU edits a file by path from another directory, checks the refusals and the restart warning's file count, then removes everything. Basic editing, directory creation and removal worked on the Dell in a brief trial. |
| 6. Persistence | **Done in QEMU.** `make disk-run`, then `format`, save a note, `shutdown` and read it after the next boot. | Host tests cut power at every write and flush of a save and cover damaged, foreign, tiny and full disks. The cold-boot test below passes in separate QEMU processes, with injected write errors and damaged saves. Only QEMU's NVMe controller is driven. The Dell's SSD stays untouched. |
| 7. Editor polish | **Done in QEMU.** The title shows the path and `New`, `Unsaved`, `RAM` or `Disk`. The footer gives each save's result, and a failed disk write names its reason. The shell says when a discard or an unsaved new file left nothing behind. | Smoke reopens, revises and discards edits in RAM and on the data disk, checks every close message and the title states beside a long path, and confirms that a discarded draft never reaches RAM or the disk. Owner review of the wording on the Dell remains welcome. |

### Cold-boot test

**Passes in QEMU.** `make smoke` runs it on a disposable 64 MiB NVMe image
in a temporary directory under `target/`. The boot image stays in snapshot
mode and the RAM-only boot still runs without a disk. The [data disk](DESIGN.md#data-disk)
notes record the NVMe choice and why.

1. In the guest, write a recognizable multiline entry in `journal.txt`
   and save it to the test volume. The editor shows `Disk` and
   `Saved on the disk`, and `ls` shows `on the disk`.
2. Shut down the VM completely. A **new QEMU process** with the same
   volume lists and reads the file. The contents match exactly.
3. Revise the entry, save, discard a later edit and check the revision
   after a cold boot. Every write fails in one session and
   only the header writes fail in another. Each time the last successful
   contents survive. Disks holding unknown data stay byte-for-byte unchanged.

## Installing on the Dell's SSD

The Latitude 5520 is dedicated to RealOS. The owner's eventual goal is to
erase its internal NVMe SSD and make RealOS the only system on it. Nothing
on the SSD needs to be kept. Development happens on a separate computer.
The owner decides when it is time. Until then, leave the SSD alone.

Take these steps in order. Each one needs the one before it. Step 2 is
the [next task](#next-task).

1. **Read the drive in QEMU.** Done in QEMU. The driver has a
   [read-only mode](DESIGN.md#read-only-drives) enforced at command
   submission, and `disk` lists GPT partitions at 512 and 4,096 bytes per
   sector. The Dell needs neither MSI-X nor ACPI MCFG, and the driver never
   enables a Host Memory Buffer. `make smoke` checks four drives byte for
   byte.
2. **Read the Dell's SSD.** Allow the Dell's controller in read-only mode.
   Show the drive's model, size and partitions in the hardware check. Keep
   this hardware test read-only.
3. **Write in QEMU.** Place step 6's format inside a partition of an
   emulated NVMe disk shaped like the Dell's. Test interrupted writes.
4. **Install.** When the owner says so, erase the SSD and write a RealOS
   layout: a boot partition with Limine and the kernel, plus a RealOS data
   partition. The Dell then starts without the USB stick. Before erasing,
   decide how later builds reach the SSD. Collect any hardware data that
   needs Linux on the Dell, or plan to use a live USB afterwards.
5. **Keep notes on the Dell.** Pass the cold-boot test on the real SSD.

A RAM-only install needs no driver: another system can write the boot
image onto the SSD. It adds little over the USB stick and makes each new
build harder to try, so wait for step 4 unless the owner prefers otherwise.

## Longer term

- **Independent programs.** Try multitasking and a small executable in its
  own address space. Demonstrate that a fault in one program leaves the
  shell usable. The system call interface is still open for design.
- **Graphical desktop.** Add mouse or touchpad input and window focus.
  Try editing a note while a star field animates in another window.
  Close either window without losing the other. Keep the text console as
  a recovery path.
- **Learnux, RealOS explaining itself.** The owner's idea: a tool inside
  RealOS for learning how it works. A split screen shows the running
  build's own source code beside commentary on the section in view, with
  search across files, symbols and notes. The commentary hasn't been
  written yet. It is refreshed when the owner decides, not with every
  change. "Learnux" is a working name.

Proposed approach for Learnux, open to revision:

- Keep commentary as plain text files in a `learn/` directory of this
  repository. Anchor each note to a file and a named item, such as `with`
  in `kernel/heap.rs`, not a line number, so notes survive nearby edits.
- Have Make pack the source and the notes into one archive per build and
  load it as a Limine module. The viewer then always shows the code that is
  running, and it needs no disk driver. Map the module read-only first.
  Modules are outside the direct map today.
- Store a short hash of the code each note describes. A check lists notes
  whose code has changed without failing the build, so refreshing the
  commentary stays a deliberate task.
- Start the panes from the editor's scrolling view. At 1280×720 each half
  is about 57 columns wide, so plan for horizontal scrolling or a wider
  mode. Directories (step 5) would help with browsing but aren't required.

Physical removable storage, networking, additional CPUs, GPU acceleration
and suspend remain open projects.

## Maintaining this plan

After each step, move observed behavior into the README and record
hardware results with their exact build in the design notes. Replace the
next task above with the first unfinished piece, its entry points and a
test someone else can run without the original chat.
