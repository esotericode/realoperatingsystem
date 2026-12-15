# RealOS roadmap

**Next task — confirm Dell shutdown with v0.1.6-b0023, then finish
editor polish.**

The goal for **v0.2.0** is to write a note, turn off the virtual machine,
start it again and read the same note. That now works in QEMU. Step 7
remains.

## Starting point

The [Dell baseline](DESIGN.md#hardware-record) is `v0.1.1-b0003`.
RealOS boots to an interactive shell in QEMU. The owner has confirmed a
successful physical USB boot on the Latitude 5520. The [README](../README.md)
lists the commands that work today. `reboot` [restarts](DESIGN.md#restart)
the Dell. In QEMU, `shutdown` [powers off](DESIGN.md#power-off) after
confirmation. On the Dell, b0022 refused shutdown because of an AML reader
bug. b0023 fixes it and awaits a physical test.
`date` reads the [firmware clock](DESIGN.md#date-and-time). Documents of up
to 1 MiB live on the [kernel heap](DESIGN.md#kernel-heap), in
[directories](DESIGN.md#directories-and-paths) navigated with paths. In
QEMU, a virtual NVMe [data disk](DESIGN.md#data-disk) keeps them across a
power-off. On the Dell, files stay in RAM for one boot. The [hardware record](DESIGN.md#hardware-record) covers the partial Dell test.
There is no user process yet. USB
boot uses UEFI and Limine. Native USB storage is a separate future driver
project.

The order below is a working plan. A new owner request or an engineering
dependency can change it. Keep each step small enough to demonstrate and
test independently. Record major choices in [DESIGN.md](DESIGN.md).

## Next task

Step 7 asks the editor to show the active path, storage type, unsaved
state and save result, and to keep the draft when a save fails. Most of
this is already in place and tested in QEMU:

- The title shows the path, shortened from the left when it is long, and
  `RAM`, `Disk` or `Unsaved`. The right side names where saves go.
- The footer reports each save and its result. A failed disk write keeps
  the draft marked `Unsaved` and offers Ctrl+S to retry.
- The smoke test reopens, revises and discards edits in RAM and on the
  data disk. It also checks that discarding after a failed save restores
  the previous text in RAM and that a cold boot loads the saved revision.

**What remains**

1. The owner liked the current size and appearance and reported that basic
   editing worked. Preserve those defaults. A detailed review of save
   messages, key hints and unsaved changes remains open.
2. Run the [existing checks](../AGENTS.md#verify-the-change), then mark
   the release **v0.2.0** and deliver a numbered USB build.

## Pending hardware session

`v0.1.6-b0023` fixes the [shutdown error](DESIGN.md#power-off) from
`v0.1.5-b0022`. The AML reader stopped at a named `OperationRegion`
operand before reaching `\_S5`. Four public Latitude 5420 and 5521
tables now give sleep type 7 on the host. Use the numbered USB image and
keep its ELF. Record each result with the image number and kernel ID in
the [hardware record](DESIGN.md#hardware-record).

Displayed kernel ID `f186a11c870b885c`. This build passed all host tests,
formatting, Clippy and the QEMU smoke, crash and USB suites.

1. Boot the **hardware check** and photograph it. The `Power off` line
   should now show a PM1a port and `type 7` instead of an error.
2. Choose **RealOS shell**, run `shutdown` and press Y. Check that the
   power light and fan turn off. Photograph any failure message. If the
   laptop hangs, hold the power button until it turns off.
3. If `Power off` still reports an error, photograph it. The message now
   ends with a DSDT offset. Optionally, on the Dell's Linux, save the table
   with `sudo cat /sys/firmware/acpi/tables/DSDT > dsdt.dat` and copy it to
   the ignored `raw/` folder in the development checkout. The host
   [replay test](REFERENCES.md#power-off) can then read that exact table.

## Remaining v0.2.0 work

| Step | What the owner can try | Evidence of completion |
| --- | --- | --- |
| 1. Restart | **Done in QEMU.** `reboot` starts a fresh session. | The smoke test restarts four times through the ACPI register and the i8042 and refuses ACPI without a reset register. The owner confirmed reboot on the Dell. |
| 2. Shutdown | **Done in QEMU.** `shutdown` powers off through ACPI S5. | The smoke test powers off q35 and i440fx from firmware ACPI mode and from legacy mode and checks the guest `SHUTDOWN` event. Host tests cover unsupported and malformed firmware data, named and called operands, and four public Latitude 5420 and 5521 tables. On the Dell, b0022 returned to the shell with an AML error before power-off. b0023 fixes the reader and awaits a physical test. |
| 3. Date and time | **Done in QEMU.** `date` reads the CMOS clock. | Host tests cover BCD and binary, 12-hour mode, leap days, the century window and invalid fields. QEMU reads a clock started before a leap-day midnight and compares its progress with `uptime`. The Dell displayed a timestamp. Its time zone remains unknown. |
| 4. Heap | **Done in QEMU.** Notes grow to 1 MiB on the kernel heap. | Host tests cover alignment, exhaustion, reuse, in-place resizing, random operations and failed growth or saves that keep the text. QEMU saves, reopens and frees a 4,590-byte note, and the crash tests hit the heap guard and a failed allocation. The Dell passed guard checks and a 256-frame test. Large notes remain untested there. |
| 5. Files and directories | **Done in QEMU.** `mkdir`, `cd` and `pwd`, and paths for `edit`, `ls`, `cat` and `rm`. | Host tests cover path parsing, name conflicts, removal rules, the entry and depth caps, a canceled edit and exhaustion that leaves the tree intact. QEMU edits a file by path from another directory, checks the refusals and the restart warning's file count, then removes everything. Basic editing, directory creation and removal worked on the Dell in a brief trial. |
| 6. Persistence | **Done in QEMU.** `make disk-run`, then `format`, save a note, `shutdown` and read it after the next boot. | Host tests cut power at every write and flush of a save and cover damaged, foreign, tiny and full disks. The cold-boot test below passes in separate QEMU processes, with injected write errors and damaged saves. Only QEMU's NVMe controller is driven. The Dell's SSD stays untouched. |
| 7. Editor polish | See the active path, storage type, unsaved state and save result. | Reopen the saved file, revise it and discard a later edit. A failed save keeps the editable draft. |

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

Take these steps in order, after v0.2.0. Each one needs the one before it.

1. **Read the drive in QEMU.** Step 6's [NVMe driver](DESIGN.md#data-disk)
   already identifies QEMU's drive, reads and writes it and flushes after
   every save. Add a read-only mode and read a partition table. Decide
   whether the Dell needs MSI-X, ACPI MCFG or the drive's Host Memory Buffer.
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
