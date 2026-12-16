# RealOS

RealOS is an independent, general-purpose operating system written in
Rust for modern x86-64 PCs. We're building it for fun and aiming to use
it for everyday work. We want a responsive desktop where applications
run side by side and a crash in one leaves the others running.

**Today** RealOS boots through UEFI to a text console. The shell can
send work to each processor that passes its startup checks. On the boot
CPU, the shell is one of several kernel threads that share it fairly,
and a key press reaches it at once even while other threads are busy.
Write a note, type `sky` to see the mountain observatory or try `flight`
to fly through the stars. The shell and editor still run inside the kernel.

**Latest Dell test — `v0.2.1-b0053`.** The owner reported that all
tests passed on the Latitude 5520, including the input test. See the
[hardware record](docs/DESIGN.md#hardware-record) for this run and
earlier USB boot, editing, restart and shutdown results.

**New since `v0.2.1-b0058`.** The boot CPU's [preemptible
threads](docs/DESIGN.md#threads) now share it [fairly](docs/DESIGN.md#scheduling-policy),
even when one wakes every few milliseconds. Type `spin 1` and `nap 1`, then `threads`
a few times: the busy thread and the napping one gain about the same
CPU time. `park 1` starts a thread that waits until stopped. `stop all`
ends them, interrupting any wait, and returns their memory. See [the
Dell check](docs/ROADMAP.md#dell-hardware-test) for this build.

**Hardware self-test.** Run `selftest` from the normal shell for a
[hardware report](docs/DESIGN.md#hardware-self-test) you can capture in
one photo. It checks the processors, timers, kernel memory and keyboard.
When prompted, leave the keyboard alone for about five seconds, then
press Space. The results stay on screen until you press Esc. The test
doesn't write to storage.

On the normal shell path, idle CPUs sleep until they have work. The
boot CPU also wakes for keys and deadlines. `acpi` reports the timer
and interrupt counts, and `cpu` explains how the kernel measured time.
See [how to repeat the Dell test](docs/ROADMAP.md#dell-hardware-test).

On the Dell, the shell, editor and files run entirely in RAM. **Files last
for one boot.** In QEMU, `make disk-run` adds a virtual NVMe data disk, and
saved notes survive a power-off. `reboot` and `shutdown` end the session
after asking, and `date` reads the firmware clock. Notes can grow to 1 MiB
on the kernel heap and live in directories. `make drive-run` shows RealOS
reading a virtual drive's partition table without writing to it.

**Where we're going.** The [roadmap](docs/ROADMAP.md) continues with
scheduling threads across all the cores. The first
[protected programs](docs/ARCHITECTURE.md#programs-and-the-system-interface)
will load from memory so we can try them before choosing a filesystem.
An early test will run the editor, a calculation and a moving star field
together. We want typing to feel as immediate and the text to stay as
easy to read as on the Dell today.

**Continuing development?** Start with [AGENTS.md](AGENTS.md) for project
goals, engineering decisions, verification and build numbering. All
development happens on the `main` branch. The [original Dell build](docs/REFERENCES.md#identify-a-build)
predates the public Git history.
In `target/`, `realos.img` and `realos-usb.img` point to the latest build
of each image type. Check the numbers before pairing files.

## Take it for a spin

With the [build tools](#build-and-verify) installed, run this from the repository root.

```sh
make run
```

Click inside the QEMU window, type `sky night` and press Enter. Use
`sky off` to get the full console back. Now try `flight`. Steer with the arrow
keys, tap Space to toggle boost and press Esc to land.
Type `reboot` and press Y to start a fresh session in the same window.
Type `shutdown` and press Y to power off the guest and close QEMU.

To watch several processors, run `REALOS_CPUS=4 make run`, then type
`cpus` and `cpus test`.

To watch threads take turns, type `spin 2`, then `threads` a few times.
Each busy thread's work and CPU time grow while you type. Try `flight`
too. Add `nap 1`, a thread that sleeps briefly every 10 ms, and its CPU
time keeps pace with the busy ones. Type `stop all` to end them.

To keep notes between runs, use `make disk-run` instead. The first time,
type `format` and press Y to prepare the empty disk. See
[Keep notes on a virtual disk](#keep-notes-on-a-virtual-disk).

| Command | What happens |
| --- | --- |
| `help` | List the built-in commands. |
| `edit` | Open `notes.txt` in the current directory. Use `edit hello.txt` or `edit /notes/day1.txt` to name a different file. |
| `ls` | List the current directory: directories first, then files and their sizes. `ls notes` lists another. |
| `cat hello.txt` | Print the contents of a saved file. |
| `rm hello.txt` | Immediately remove the named file or empty directory. |
| `mkdir notes` | Make a directory. Its parent must already exist. |
| `cd notes` | Move into a directory. `cd ..` goes up and `cd` alone returns to `/`. The prompt shows where you are. |
| `pwd` | Print the full path of the current directory. |
| `disk` | Show the data disk, its size and what it holds. |
| `format` | Prepare an empty data disk after you press Y, and save the files in RAM on it. |
| `sky` | Show the landscape at dusk, then cycle through night, dawn and dusk. |
| `sky night` | Choose a scene directly with `sky dusk`, `sky night` or `sky dawn`. |
| `sky off` | Hide the landscape and restore the extra text rows. |
| `flight` | Fly through a star field and return to the same console. |
| `about` | Inspect the display mode, usable memory at handoff and keyboard queue overflow count. |
| `cpu` | Compare supported and enabled features. See the time source, rate and calibration details. |
| `acpi` | See the CPU count, interrupt controllers, firmware routes and active controller. `Wake timer` names what wakes the CPU, and `Timer IRQs` counts its interrupts. |
| `cpus` | Count the CPUs ACPI enables, Limine started and RealOS runs, then see each CPU's timer interrupts, wakeups, jobs and state. |
| `cpus test` | Check the lock, heap and clocks on all online CPUs and wake each idle CPU 100 times. |
| `selftest` | Check CPU startup, timer delivery, memory, sharing, wakeups and time through idle. Press Space when prompted and Esc to return. Stop background threads first. |
| `protect` | Check active kernel page permissions and the guards around every CPU's and thread's stacks and the heap. |
| `memory` | Compare boot-time ranges, free 4 KiB frames, allocator overhead, kernel heap use and the frames behind CPU and thread stacks. |
| `threads` | List every thread: its CPU, state, CPU time, how often it ran and was preempted, and its name. |
| `spin 2` | Start busy threads that the shell owns. Each counts passes over its own 4 KiB buffer as work. Omit the count for one. |
| `nap 2` | Start threads that work for 9 ms, then sleep for 1 ms, over and over. They get the same share of the CPU as busy threads. |
| `park 2` | Start threads that hold 4 KiB and wait with no deadline until stopped. |
| `stop 3` | Stop a thread the shell started, ending any wait it is in, and wait until it releases its memory. `stop all` stops all of them. |
| `stress 256` | Write and check two patterns across 1 MiB of scratch RAM, then release it. Use 1–256 pages or omit the count for 64. |
| `memmap 2` | Inspect the second page of physical address ranges. Start with `memmap`. |
| `display` | Inspect the framebuffer, color shifts and text cell size. |
| `dmesg` | Read the boot checkpoints, firmware mode and kernel build ID. |
| `keytest` | Watch scan codes and decoded key events until Esc. |
| `date` | Read the date and time from the PC's battery-backed clock. It has no time zone. |
| `uptime` | Read hours, minutes, seconds and milliseconds since the early CPU check. |
| `reboot` | Restart after you press Y. Any other key cancels. Files in RAM are lost. `reboot acpi` and `reboot i8042` try one method. |
| `shutdown` | Power off through ACPI after you press Y. Any other key cancels. Files in RAM are lost. |
| `echo hello` | Print a message. |
| `clear` | Clear the text while keeping the view. |

Up and Down recall the last eight commands. Left, Right, Home, End, Backspace
and Delete edit a line. Esc or Ctrl+C cancels it. Ctrl+L clears the console
and keeps your draft. Input is US ASCII. The shell accepts 431 characters,
enough for `mkdir ` and a full 425-character path. If you type past the
limit, Enter cancels the command. Press Esc to start over.

## Write a note

1. Type `edit` and press Enter. The title shows `New` until the first
   save. Type a few lines. Use the arrows, Home, End, Delete and Backspace
   to edit. Long lines scroll horizontally. The title shortens long paths
   from the left to keep the filename and save state visible.
2. Press Ctrl+S to save. The title changes from `Unsaved` to `RAM`, or to
   `Disk` with a data disk. Press Esc to return to the shell. If you have
   unsaved changes, Esc asks for a second press to discard them, and the
   shell confirms the discard.
3. Run `ls`, then `cat notes.txt`. Run `edit` again to continue.

**Without a data disk, saved files vanish when the VM exits, crashes or
reboots.** The editor title and `ls` say where files are kept. The file
store keeps up to 1,024 files and directories on the kernel heap, nested
up to 16 levels below `/`. Each file holds up to 1 MiB. If memory runs out,
the editor refuses the key or the save and keeps your text and the last
save. `memory` shows how much of the heap is in use.

Paths work as on other systems. `/notes/day1.txt` starts at the root and
`day1.txt` starts in the current directory. `.` is the current directory
and `..` its parent. Names are case-sensitive and can use 1–24 ASCII letters,
digits, dots, underscores and hyphens. `rm` refuses a directory that still
holds something or that you are in. The editor accepts printable US ASCII
and newlines. Shell output, including `cat` and `keytest` events, is mirrored
to the serial terminal.

## Keep notes on a virtual disk

`make disk-run` boots QEMU with `target/data.img`, a 64 MiB virtual NVMe
disk that it creates once and keeps. The boot image stays in snapshot
mode. Only the data disk keeps writes. To use a different disposable
image, run `make disk-run DATA_DISK=path/to/disk.img`. The launcher creates
a missing file and preserves an existing one. Use a regular file separate
from the boot image, sized in whole 4 KiB blocks.

1. On an empty disk, RealOS says `Empty data disk found`. Type `format` and
   press Y. Files already in RAM move to the disk.
2. Write and save a note. The editor shows `Saved on the disk`, and `ls`
   shows `on the disk`. Each save, `mkdir` and `rm` is written and flushed
   before the shell reports it.
3. Type `shutdown`, press Y, then run `make disk-run` again. RealOS loads
   the files and `cat` shows the same text.

A save never overwrites the previous one. After a power cut, RealOS loads
the newest complete save. A failed save leaves an `Unsaved` draft open.
Retry with Ctrl+S or press Esc twice to discard the draft and return to
the previous copy in RAM. If the final flush fails, check the disk after
reboot. A failed write after `mkdir` or `rm` leaves that change in RAM
until a later successful save.

RealOS formats only a disk that reads as all zeros, from 1 MiB to
256 MiB plus 8 KiB. It refuses conflicting or foreign headers. Delete
`target/data.img` to start over. `cargo clean` deletes it too, along with
the rest of `target/`.

This build writes only to QEMU's NVMe controller with the launcher's
`realos-data` serial. The Dell's internal SSD is listed by `disk` and left alone.

## Look at another drive

`make drive-run` builds the numbered USB image and boots QEMU with it as
a second NVMe drive, beside the data disk. Type `disk`. Under the data
disk, RealOS lists the drive as `read-only` with its partition table:

```text
Drive        NVMe at 00:02.0    QEMU NVMe Ctrl    read-only
Capacity     128 MiB    512-byte sectors
Partitions   GPT    1 of 128 entries used
  #  Start      Size       Type                Name
  1  1 MiB      126 MiB    EFI system          RealOS
```

To read a different image, set `REALOS_DRIVE=path/to/image` for
[scripts/qemu](scripts/qemu). Any regular file in whole 512-byte sectors
works, including the boot image. RealOS sends a read-only drive no write
commands, and QEMU refuses writes to it as well. If the primary partition
table is damaged, `disk` says so and lists the backup copy. RealOS repairs
nothing. QEMU's firmware does repair a damaged table on a drive it may
write, as the UEFI specification asks, so the launcher keeps it read-only.

## If the kernel stops

Photograph the entire report before restarting. Keep the matching kernel
ELF. A CPU exception includes the vector, instruction address and register
state. A page fault also shows the attempted access and virtual address.
A Rust panic includes a message and source location when available.
[Fault diagnosis](docs/REFERENCES.md#capturing-a-fault) explains how to
match a photo to an ELF and look up an address. Before video is usable
only serial diagnostics are available. A hang or abrupt reset can leave
no report.

## Boot from USB

Use `make usb-run` to try the USB menu in QEMU. On the Dell, use F12 to
select a prepared disposable USB drive from the one-time UEFI boot menu.
At the RealOS menu, **press Down once and Enter within five seconds for
the shell**. The USB image requests 1920×1080.

| Menu entry | What to expect |
| --- | --- |
| **RealOS hardware check** | Default after five seconds. Shows the build ID, processor, clock, display, memory and firmware routes. It **stops by design** before keyboard and timer interrupts, even if calibration fails. Restart to choose another entry. |
| **RealOS shell** | Interactive console with automatic interrupt routing. Start with `selftest`. Use `cpus`, `cpu`, `acpi` or `keytest` for details. |
| **RealOS shell (legacy PIC)** | Forces `irq=pic` for comparison if the normal shell has trouble on a compatible PC. The PIT wakes the CPU every 10 ms here. |
| **RealOS keyboard check** | Polls the keyboard with interrupts disabled and no timer. Tap A and Left to see key events. Esc ends the test and leaves the result visible. |

The firmware can leave the keyboard flag clear even when the built-in
keyboard works. The hardware check only reports the flag. The shell and
keyboard check try the controller on supported machines.

The hardware check also shows the firmware's reset register, the
power-off registers and sleep type RealOS would use, and the clock's
century register. `reboot` in the shell
restarts through the firmware, which then follows its own boot order.
The one-time F12 choice may not survive a restart, so be ready to select
the USB drive again. From the RealOS menu, the hardware check starts again
after five seconds. On unfamiliar firmware, `shutdown` may be unavailable.
The hardware report and `acpi` show the reason on the `Power off` line.

The build creates an unsigned image file and never flashes a drive.
UEFI and Limine load RealOS. The kernel requires an i8042-compatible
keyboard for input and has no native USB stack, physical disk support or installer.
This build lists the internal SSD's controller but never reads or writes
the drive. Photograph any failure and record the menu choice and numbered
image.

## Build and verify

On Linux, install rustup, a host C linker, GNU Make, Python 3.11 or newer,
curl, sha256sum, tar, xz and mtools. Use QEMU system x86-64 with OVMF
firmware and a graphical backend for interactive runs. USB packaging uses
util-linux `sfdisk`. Install GNU binutils for `readelf`, `nm` and `addr2line`
in the USB and crash tests.

The first build fetches the [pinned toolchain](rust-toolchain.toml) via
rustup, the [locked dependencies](Cargo.lock) and a checksum-verified
Limine release. The [Makefile](Makefile) also supports local tools in
`.tools/bin/`. If firmware discovery fails, set `OVMF` to the absolute
path of an x86-64 OVMF firmware file. QEMU uses a virtual disk in snapshot
mode and no network adapter. Interactive runs restart when the guest resets.
The tests add `-no-reboot` so an unexpected reset ends QEMU, except where a
test expects one. The build needs no root access or mounts.

### Verification

Run `make check` to test the Rust code without creating an image. Before a
hardware test, run the whole suite sequentially from the repository root.
One Make invocation shares a single build number across the suites.

```sh
make -j1 check smoke crash-test usb-test
```

| Command | Result |
| --- | --- |
| `make image` | Build a 32 MiB FAT image in `target/RealOS-v*.img` with Limine and the release kernel. |
| `make run` | Launch it with QEMU software emulation, 256 MiB RAM, one CPU and serial logs in the terminal. |
| `make disk-run` | Launch it with a persistent 64 MiB NVMe data disk at `target/data.img`, created if missing. |
| `make drive-run` | Also attach the numbered USB image as a read-only NVMe drive. `disk` lists its partitions. |
| `make run ACCEL=kvm RESOLUTION=1920x1080` | Try hardware virtualization and a larger display on a KVM host. |
| `make usb-image` | Build and check a 128 MiB GPT image with a FAT32 EFI system partition at `target/RealOS-v*.raw`. |
| `make usb-run` | Boot this image through an emulated xHCI controller in QEMU. |
| `make usb-test` | Test the report and normal shell with eight virtual CPUs, all online in the shell, the PIC shell with one, polled input with HPET and PIT removed, and the report with neither timer nor keyboard. Run `selftest` with a simulated Space press in both shells. Check that `flight` advances without input and that the normal shell arms no timer while idle. Repeat the thread check in both shells. |
| `make test` | Run processor, clock, wake timer, wait, lock, scheduler, crash election, job mailbox, ACPI, frame allocator, heap, paging, keyboard, path, file, editor, PCI, NVMe, partition table and disk format tests on the host. |
| `make check` | Run those tests, Rust formatting checks and Clippy on host and kernel code. |
| `make smoke` | Exercise the shell, hardware probes, files and directories, including a note larger than 4 KiB, through QEMU keyboard events, screen captures and the serial log. Compare elapsed time to the host on HPET and PIT boots. Check that an idle prompt arms no timer, boot without a PIT and try the TSC deadline under KVM when `/dev/kvm` is available. Bring two, four and eight CPUs online, one guest in xAPIC mode and eight CPUs under KVM when available, and run `cpus test` on each. Run `selftest` on two CPUs and under KVM when available. Run two busy threads beside the shell, type, fly and stop them, then check that their memory and stack slots return. Check that a busy thread and one that naps every slice get similar CPU time, and that `stop` ends a parked thread's wait. Pass `cpus test` on two CPUs while threads spin. Test the calendar clock around leap-day midnight. Restart the guest four times in two machines and check each fresh session. Power off q35 and i440fx guests from firmware ACPI mode and from legacy mode. Then run the cold-boot test on a disposable NVMe disk in separate QEMU processes. It covers failed writes, damaged saves and disks RealOS must leave alone. Finally, list the partitions of four read-only drives beside a data disk and check that none changed. |
| `make crash-test` | Check 23 failure cases in disposable VMs, including a missing TSC, unavailable calibration, a silent local timer, a PIC shell without a PIT, kernel and thread stack overflows, a thread that sleeps holding a lock, a double fault and a second failure after a report. Four-CPU cases fail on the boot CPU and on another CPU, stop the others by NMI and report a CPU that ignores it. Four more guests check how `cpus test` and `selftest` report damaged blocks, missing clock samples, skewed clocks and partial CPU startup. Requires GNU addr2line, nm and readelf. |

The ordinary image requests 1280×720. `RESOLUTION` changes this request
only for the ordinary image. [scripts/qemu](scripts/qemu) accepts `ACCEL`,
`REALOS_MACHINE`, `REALOS_RAM`, `REALOS_CPUS`, `REALOS_DISK` and `REALOS_DRIVE`. The smoke test saves
screenshots and `serial.log` under `target/`. Check the display line for
the actual mode. Close the guest before rebuilding its image.

### Numbered builds

Every Make invocation that builds the kernel reserves a fresh number.
Fresh clones start above the last shared build. Later numbers are local
to each checkout, so coordinate releases between machines.
Keep the numbered USB `.raw` and matching `.elf` together. The smaller
`.img` is for direct QEMU boots. Copy deliveries out of `target/` before
`cargo clean`. Only the local counter survives cleaning.

To replay an existing USB image without rebuilding, substitute its path
in this example. [Build identification](docs/REFERENCES.md#identify-a-build)
explains how to check the exact kernel and match a fault report.

```sh
REALOS_USB=1 REALOS_IMAGE=target/RealOS-v0.2.1-b0053.raw scripts/qemu -serial stdio
```

## How it works

- `kernel/boot.rs` and `kernel/link.ld` handle the Limine handoff.
  `kernel/descriptors.rs` installs each CPU's GDT and TSS, the shared IDT
  and the boot CPU's exception stacks.
  `kernel/irq.S` provides interrupt and exception entry points.
- `src/frames.rs` and `kernel/memory.rs` manage physical frames.
  `src/heap.rs` and `kernel/heap.rs` run the kernel heap in a fixed window
  of up to 64 MiB. `src/paging.rs` and `kernel/memory/paging.rs` build a fresh
  address space and verify permissions before switching to it. Both boot
  modes require four-level paging, write protection (WP) and execute
  disable (NX). The USB report shows WP + NX after the switch.
- `src/acpi.rs` and `kernel/platform.rs` validate and decode the firmware
  tables. `kernel/apic.rs` routes the keyboard to the boot CPU, runs each
  CPU's local timer in TSC-deadline or one-shot mode and sends IPIs. `src/timer.rs`
  measures the one-shot countdown and converts waits to counts.
- `src/cpu.rs` decodes CPUID and control registers. `kernel/processor.rs`
  checks the processor at boot. `src/clock.rs` and `kernel/clock.rs` use
  the time stamp counter (TSC) for [monotonic time](docs/DESIGN.md#clock).
  The hardware report explains any calibration failure. The interactive shell
  requires a usable rate. The keyboard check skips calibration.
- `kernel/hardware.rs` handles serial output, the fallback PIC, the PIT,
  the CMOS clock and the keyboard interrupt queue. `src/rtc.rs` validates
  and decodes clock readings. `src/wait.rs` sleeps until a key or a
  deadline without losing a wakeup. No timer runs while the prompt waits
  for a key. The PIT ticks only on the legacy PIC path.
- `kernel/threads.rs` runs kernel threads on the boot CPU, each with its
  own guarded stack, and switches between them on timer and keyboard
  interrupts. `src/sched.rs` decides which thread runs next, giving each
  an equal share by the CPU time it has used, and when the timer must
  fire. See [threads](docs/DESIGN.md#threads).
- `src/lock.rs` provides the spinlocks that guard the heap, serial output,
  run queues and device port pairs. Holding one keeps the thread on its CPU. `src/stop.rs` elects one CPU to report a crash
  and bounds its wait for the others. See [sharing](docs/DESIGN.md#sharing).
- `kernel/cpus.rs` releases the CPUs Limine started, keeps each CPU's
  block and runs jobs on idle CPUs. `src/mailbox.rs` passes a job and its
  result between two CPUs. See [processors](docs/DESIGN.md#processors).
- `kernel/selftest.rs` runs the hardware checks and prints each result to
  the console and serial port. `src/selftest.rs` checks CPU coverage and
  idle observations, compares clocks and counts results.
- `src/i8042.rs` handles the keyboard controller handshake.
  `src/keyboard.rs` decodes scan codes in the foreground.
- `src/power.rs` chooses a restart method. `src/aml.rs` reads the `\_S5`
  sleep type from the DSDT without an AML interpreter. `kernel/power.rs`
  performs the restart or ACPI soft-off and waits a bounded time, so a
  failed request returns to the shell.
- `kernel/crash.rs` reports fatal failures separately from the shell.
  `kernel/diagnostics.rs` handles hardware queries and keyboard tests.
- `src/editor.rs` implements shell line editing. `src/path.rs` parses
  paths. `src/files.rs` holds the directory tree and editable documents
  on the heap. `kernel/notepad.rs` handles the editor UI and listings.
- `src/store.rs` defines the disk format. `src/pci.rs` and `src/nvme.rs`
  decode PCI and NVMe structures. `src/gpt.rs` reads GUID partition
  tables and `src/units.rs` formats sizes. `kernel/disk.rs` drives NVMe
  controllers, read-only except for the data disk. `kernel/storage.rs`
  decides where each change is kept and lists the other drives.
- `kernel/main.rs` dispatches trusted built-ins. There are no user processes.
- `kernel/video.rs` and `kernel/console.rs` draw changed text cells into a
  32-bit RGB framebuffer. The landscape, wordmark and moving stars are drawn
  in Rust in `kernel/scene.rs` and `kernel/flight.rs`.

See the [architecture](docs/ARCHITECTURE.md), [design decisions](docs/DESIGN.md),
[technical references](docs/REFERENCES.md) and [next task](docs/ROADMAP.md#next-task)
before extending the kernel.
