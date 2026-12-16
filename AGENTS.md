# Working on RealOS

RealOS is a Rust hobby OS for the joy of using a computer you built.
The owner has booted it from USB on a Dell Latitude 5520. The long-term
goal is a real, modern OS: every CPU core in use, programs running side by
side in protected memory, a graphical desktop, and a system that is fast
yet stable on current Intel and AMD PCs. [The architecture](docs/ARCHITECTURE.md)
describes it. The owner prefers doing it right to doing it fast. Each
milestone should still give them something they can try. Prioritize
correctness, stability and a quick response to input.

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
- Build for the architecture, not only for the next demo. Before writing
  code, check that it would survive several CPUs, preemption, user
  programs and hardware other than the Dell. A shortcut that would not is
  a stopgap: add it to the architecture's table with the step that will
  replace it, and keep it small. If a step can't fit the architecture,
  propose a change to the architecture instead of working around it.
- Favor simple, familiar designs. The kernel is monolithic Rust with a
  small assembly boundary, with drivers inside it. RealOS has its own
  system interface. Linux or POSIX binary compatibility is a non-goal.
  C, assembly, crates and firmware are options when they help, and open-source
  code may be ported. Keep hardware assumptions near the driver. Cite the
  relevant source revision or specification section and track notices for
  reused work. Copy only code under a permissive license until the owner
  chooses a [project license](docs/ARCHITECTURE.md#licensing).
- Target modern hardware: UEFI, ACPI, PCI Express, NVMe, xHCI and
  multicore x86-64 CPUs about as new as the Dell. Don't add support for
  legacy hardware such as BIOS boot, floppy or optical drives, IDE or
  spinning disks.
- Prefer current stable Rust and tools. Check for updates at milestone
  boundaries or toolchain changes, including binaries under `.tools/bin/`
  when present. Pin tested versions and document exceptions in
  [the toolchain notes](docs/REFERENCES.md#toolchain-and-specifications).
- Keep the regular console clean and artwork opt-in. Preserve fast typing,
  visible errors and an obvious way back from interactive tools. Keep work
  in interrupt handlers bounded. Exercise ordinary logic in `src/` on the
  host and document the invariants behind each unsafe boundary.
- Preserve the USB report that works before keyboard and timer setup.
  Test the polling keyboard path separately from the interrupt-driven shell.
  The Dell can have a working i8042 even with its firmware flag clear.

## Storage and hardware

Develop storage on regular image files and disposable QEMU guests. Keep
the boot image in snapshot mode. Reading the Dell's internal SSD is
allowed. Writing or erasing it, as the [installation](docs/ROADMAP.md#v080-installation)
plans, needs the owner's go-ahead at the time. Nothing on the SSD needs to
be kept. Building an image does not authorize writing a physical drive.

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
