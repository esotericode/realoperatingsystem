# Working on RealOS

RealOS is a passion project with a practical goal. Build an independent,
general-purpose Rust OS for modern PCs that the owner can enjoy using
every day. Aim for a responsive desktop, protected applications that can
run together, and reliable use of multiple cores. The Dell Latitude 5520
is the first physical test machine. The owner wants it done right, even if
that takes longer. Check new code against [the architecture](docs/ARCHITECTURE.md)
so it won't be thrown away when threads, programs or more CPUs arrive.
Keep the system useful at each step.

## Start here

1. Read the owner's latest request and check `git status -sb` and
   `git log -5 --oneline`. Preserve unrelated work. All development
   happens on `main`. The original local history and its `v0.1.1-b0003`
   Dell baseline tag predate the public repository. Don't base new work on them.
2. Read [the architecture](docs/ARCHITECTURE.md) for where the system is
   going, and [the roadmap](docs/ROADMAP.md) for the current milestone, next
   task and acceptance checks. When asked to continue, start with its first
   open task unless the owner gives a different priority.
3. Use the [README](README.md) for setup, commands and the source map.
   Read the relevant [design decisions](docs/DESIGN.md) before changing
   kernel behavior. [Technical references](docs/REFERENCES.md) cover
   hardware sources, toolchain exceptions and matching reports to binaries.

Run commands from the directory containing `Makefile` and `Cargo.toml`.
`make check` exercises the host tests and Rust checks without numbering an
image. `make run` opens the shell in QEMU. `make usb-run` opens the USB menu
in QEMU. Both run targets build a new numbered image.

## How to make decisions

- Agents may make substantial engineering decisions. Explain the reason,
  tradeoffs and verification for a major change in the design notes. Ask
  when an owner preference or consequential change of scope matters.
- Design interfaces around what an application or driver needs to do.
  Identify who owns a resource, who can share it, how a caller waits and
  what happens on failure or exit. Start with the simplest implementation
  that meets those needs. Defer frameworks without a concrete user.
- Preserve working behavior and tests. Replace one implementation at a
  time behind a small interface. Check assumptions about preemption,
  interrupts and other CPUs before changing who can call the code.
  Give temporary implementations a [replacement condition](docs/ARCHITECTURE.md#what-todays-code-becomes).
  Distinguish the owner's decisions, owner-approved recommendations,
  proposals and open questions in the [decision log](docs/ARCHITECTURE.md#decision-log).
  The first two carry the owner's authority. Preserve the direction they
  set, and propose a change there rather than drifting from it. A roadmap
  entry alone does not settle a design choice.
- Favor simple, familiar designs. The kernel is monolithic Rust with a
  small assembly boundary, with drivers inside it. RealOS has its own
  system interface. Linux or POSIX binary compatibility is a non-goal.
  C, assembly, crates and firmware are options when they help, and open-source
  code may be ported. Keep hardware assumptions near the driver. Cite the
  relevant source revision or specification section and track notices for
  reused work. Copy only code under a permissive license until the owner
  chooses a [project license](docs/ARCHITECTURE.md#licensing).
- Select features and drivers by discovered capabilities. Keep Dell quirks
  local to the driver and test a different configuration where relevant.
  Follow the [hardware baseline](docs/ARCHITECTURE.md#hardware-baseline).
  Keep BIOS boot, floppy and optical drives, IDE and spinning disks
  outside the current scope.
- Prefer current stable Rust and tools. Check for updates at milestone
  boundaries or toolchain changes, including binaries under `.tools/bin/`
  when present. Pin tested versions and document exceptions in
  [the toolchain notes](docs/REFERENCES.md#toolchain-and-specifications).
- Keep the regular console clean and artwork opt-in. Preserve the readable
  32-pixel type at 1080p, fast typing, visible errors and an obvious way
  back from interactive tools. Bound the work in interrupt handlers.
  Exercise ordinary logic in `src/` on the host and document the
  invariants behind each unsafe boundary.
- Preserve the USB report that works before keyboard and timer setup.
  Test the polling keyboard path separately from the interrupt-driven shell.
  The Dell can have a working i8042 even with its firmware flag clear.
- The owner wants RealOS fast, responsive and efficient. Use
  [performance comparisons](docs/DESIGN.md#when-to-measure-performance)
  to catch regressions, investigate something that feels sluggish or
  answer a question that could change a decision. Don't spend development
  time chasing benchmark numbers. Never invent a latency, startup,
  throughput or memory target to complete a milestone. Keep correctness
  tests for lost input, timeouts, resource leaks and stalled work.
  If a numerical limit matters, document who or what requires it.

## Storage and hardware

Develop storage on regular image files and disposable QEMU guests. Keep
the boot image in snapshot mode. Reading the Dell's internal SSD is
allowed. [Installation and recovery](docs/ROADMAP.md#v080-installation-and-recovery)
start on disposable virtual disks. Obtain the owner's go-ahead for the
specific physical drive and operation before writing or erasing it.
Preserve personal files across upgrades. Building an image does not
authorize writing a physical drive.

`HARDWARE.md` and `raw/` are optional, ignored local material with unique
identifiers. Keep reports, raw dumps and machine-specific identifiers out
of Git. Record only the observations needed for development. Discover
hardware at runtime wherever values can vary.

## Verify the change

| Change | Checks |
| --- | --- |
| Rust | `make check` |
| Guest behavior | Add `make smoke` and a regression for the new behavior |
| Boot, exceptions or emergency display | Add `make crash-test` |
| USB image, handoff, keyboard or interrupt routing | Add `make usb-test` |
| Build for a physical test | Run `make -j1 check smoke crash-test usb-test` in one invocation |
| Documentation only | Check changed links, instructions and claims against the repository |

The suites share output paths. Run them sequentially. The [verification
guide](README.md#build-and-verify) lists dependencies and what each suite
covers. Separate host, QEMU and physical evidence. Report any untested paths.

## Number and preserve builds

Use Make for every image. Each new build needs a new, visible number,
even when the source is unchanged. For USB delivery give the owner
`RealOS-v<version>-b<number>.raw` and the matching `.elf`. Use that same
label on build archives and screenshots. Keep the menu, welcome, report
and panic labels in sync. Preserve previous deliveries. After preparing
a shared image, advance `LAST_SHARED_BUILD` in [version.py](scripts/version.py)
to its number before publishing the source. The counter is local to one
checkout, so coordinate parallel deliveries. Keep deliverables outside
`target/` before cleaning.

The [Dell baseline](docs/DESIGN.md#hardware-record) is tagged
`v0.1.1-b0003` in the original checkout. Keep that tag fixed. See [build identification](docs/REFERENCES.md#identify-a-build)
for matching an image to its ELF and source.

## Leave a useful handoff

Update the README for user-visible behavior, the design notes for changed
invariants and the roadmap when progress changes the next task. Record how to
try the change, what passed, any known failure and the next concrete step.
Make focused commits using the repository-local identity. Push only to a
designated project remote when appropriate.
