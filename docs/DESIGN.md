# RealOS design decisions

These notes describe the running system and the evidence behind its design.
The [architecture](ARCHITECTURE.md) describes the general-purpose OS we
want to use every day. Keep experiments small enough to understand and
easy to undo. Record the tradeoffs here as each change lands.

## Interaction goals

Keep the console readable and full height with a dark background, warm
highlights and a bright block cursor. The standard QEMU image goes straight
to the shell. The USB image defaults to a hardware report so the owner can
photograph it even if input fails. See the [USB menu](../README.md#boot-from-usb).

The shell is a built-in kernel monitor with line editing, history and
commands that inspect live state. `sky` reveals the landscape and `sky off`
restores the space to the console. Preserve that choice across clears and
flights. Aim for immediate keystroke feedback even while a scene is
changing. Avoid staged boot messages and artificial delays.

The [roadmap](ROADMAP.md) gives the next interactive milestone and its
acceptance tests. A graphical desktop is a longer-term goal. Keep a text
console available even if the compositor fails.

## Kernel boundaries

RealOS runs a modular monolithic Rust kernel. The shell runs on the boot
CPU and the [other processors](#processors) take short jobs. Keep privileged
operations in the platform layer and prefer ordinary, testable Rust elsewhere.
These boundaries describe the kernel today. The [architecture](ARCHITECTURE.md)
describes where they are going, including several CPUs, threads, user
programs and a driver model, and which of today's choices are stopgaps.

- **Boot.** Use Limine to load a freestanding x86-64 ELF through UEFI. Validate
  the boot protocol and framebuffer layout before drawing. Treat the memory
  map as input, never as permission to overwrite arbitrary physical memory.
- **Memory.** Allocate complete 4 KiB pages from usable RAM above 1 MiB.
  Reject malformed ranges and overlap with usable RAM before writing any
  metadata. Keep the kernel, active tables, display, firmware and loader
  responses reserved. Keep bootloader memory reserved while any responses are
  still in use. The [kernel heap](#kernel-heap) takes a fixed share at boot.
- **Interrupts.** Discover controllers and interrupt overrides from ACPI.
  Route the keyboard through the I/O APIC to the boot CPU and wake each
  CPU with its local APIC timer at a deadline or another CPU's IPI. Keep the legacy PIC and its
  periodic PIT for diagnosis on compatible hardware. Queue input, then
  decode it, run commands and draw in the foreground. Sleep between events.
- **Sharing.** Give every piece of shared kernel state an owner or a lock
  before a second CPU or thread can reach it. See [sharing](#sharing).
- **Storage.** Keep files in RAM unless a [data disk](#data-disk) holds a
  RealOS volume. Write each change through to the disk before reporting it.
  Never write to a disk RealOS does not recognize.
- **Display.** One writer owns the framebuffer. Respect stride and color
  masks. Paint only changed areas on ordinary keypresses. Keep the line
  editor independent of pixel geometry and device registers.
- **Reliability.** Give early failures a serial diagnostic and a safe halt.
  After validating the framebuffer, report fatal errors there even if the
  console has yet to start. Keep the exact ELF with each hardware test image.
  Test logic on the host and boot the real kernel under QEMU. Exercise the
  emulated keyboard and examine pixels, including error paths and scrolling.
  Keep hardware checks separate from emulator results.
- **Responsiveness.** Prioritize input ahead of optional animation work.
  Preserve the [Dell experience](#hardware-record) as programs and drivers
  begin sharing the machine.

## When to measure performance

RealOS should be fast, responsive and efficient. Measurements serve that
goal. They catch regressions and explain something that feels sluggish.
They are not a score to chase.

Start with a decision. What did someone notice, what two cases can we
compare, and what would we change if the difference held up? If there is
no useful answer, try the feature, check correctness and move on. Routine
development needs no separate performance suite or score.

| Question | Comparison | What we would do |
| --- | --- | --- |
| Did scheduling make typing uneven? | Replay the same edit on the same machine before and after scheduling. On the new build, repeat while a background job runs. | If pauses repeat, trace the input queue, wakeup and drawing separately. Check that the job also makes progress. |
| Does a desktop change delay the first thing a person can do? | Compare the previous and candidate builds from the same start event until a test key is accepted and drawn. Record the first visible frame separately. | If an optional service delays interaction, try starting it later and check the first action again. |
| Is the file cache worth its memory? | Read the same file cold and warm. Compare device reads and retained pages under memory pressure. | Keep the cache if it saves useful I/O and releases memory when needed. |

Suppose the desktop starts in 1.5 seconds. That observation alone gives
us no reason to optimize startup. If the first window appears sooner but
ignores the first keystroke, fix the missed input first.

For a comparison, record the builds, hardware or VM configuration,
workload and exact start and end events. Keep cold and warm runs separate.
Repeat enough to tell a consistent change from run-to-run variation.
Look at typical behavior and long pauses. If the evidence is noisy, say
so. Do not use QEMU timings to set expectations for the Dell.

The useful opportunity **before preemption** is to preserve a repeatable
typing scenario while the single-CPU console still exists. Reuse the
smoke test's input and screen checks. Keep a numbered reference build.
If lightweight tracing would help, sample from enqueueing a key in the
kernel to the last framebuffer write for its echo. Keep logging out of the
measured path. That interval excludes keyboard scanning and panel refresh.
Skip the timing work if it would delay the scheduler. The b0022 feedback
is qualitative and supplies no numeric baseline.

Keep testing lost input, hangs, time going backwards, leaks and damaged
saves as failures. A device deadline, a chosen display refresh interval
or a demonstrated user need can justify a specific bound. Record its
source and what happens when it is missed. Test harness timeouts prevent
stuck runs. They do not define how fast RealOS should feel.

## Hardware record

The physical target is a **Dell Latitude 5520** booted from removable USB
media through 64-bit UEFI. The [build identification guide](REFERENCES.md#identify-a-build)
explains how to match a report, source commit, image and kernel ELF.

| Build and displayed kernel ID | Evidence from the Dell |
| --- | --- |
| v0.1.0 · `480bae3ccfe26524` | The hardware report worked. The shell panicked on the clear FADT keyboard flag before sending any keyboard commands. Timer setup comes later, so zero ticks was expected. |
| **v0.1.1-b0003** · `60a64608ca81b4e5` | The owner reported a successful USB boot and success with everything they tried. This is the working baseline, tagged at `1bc8cdf` in the original local history. The owner did not itemize the commands or interrupt mode tested. |
| **v0.1.5-b0022** · `b6edff57a104614f` | The December 15, 2026 USB test reached the hardware report and interactive shell. The owner confirmed a successful reboot. Shutdown returned to the prompt. |
| **v0.1.6-b0023** · `f186a11c870b885c` | The owner ran `shutdown` from USB and reported that the laptop appeared to power off. This is the first Dell test of the S5 register writes. No photos or `Power off` line were recorded. |
| **v0.2.1-b0053** · `8ee6a300e1fa4b75` | On December 16, 2026, the owner reported that all tests passed on the Latitude 5520, including the input test. The build and ID match the image supplied for the [hardware test](ROADMAP.md#dell-hardware-test). The menu entry and individual readings were not recorded. |

**Owner feedback on b0022.** Editing files, creating directories and
removing items worked in a brief trial. The owner especially liked the
large, easy-to-read type and the overall appearance, and noticed no lag
or flicker. Preserve the current 32-pixel Noto Sans Mono default at
1920×1080 and the responsive feel of typing. This was a first impression,
with no timing measurements or exhaustive editor and filesystem tests.

**What the photos confirmed on b0022**

- The shell reported xAPIC and I/O APIC routing and acknowledged keyboard
  scanning even though the FADT did not advertise the i8042.
- `date` printed `Tue 2026-12-15  21:46:00`. The clock's time zone is unknown.
- `memory` showed 158 ranges and a 64 MiB heap. `protect` passed, including
  both guards on all six stacks and the heap. `stress 256` verified and
  released 1 MiB. The free frame count returned to 4,075,809.
- `disk` reported RAM-only files and listed the internal NVMe controller
  as left alone.
- `shutdown` printed `No ACPI power-off: \_S5 element is not a constant.`
  Discovery had already rejected the firmware data. The command returned
  before confirmation or any power-off register writes.

The first report showed 1920×1080 video at 7680 bytes per row, 15,987 MiB
usable RAM at handoff, eight enabled logical processors and one running.
Firmware advertised legacy PIC support, I/O APIC 2 with GSI base 0, timer
GSI 2 and keyboard GSI 1. Both routes were edge-triggered, active high.
Discover these values at boot. A firmware route alone cannot demonstrate
interrupt delivery.

Separately, the baseline passed 26 host tests. QEMU covered the interactive
shell, editor, memory checks, 13 crash cases and all four USB entries,
including xAPIC and legacy PIC routing, keyboard polling without a PIT and
the hardware report without a keyboard controller or PIT. See
[verification](../README.md#verification) to repeat these checks on a new build.

For future physical tests record the image number, kernel ID, selected menu
entry and what actually ran. If the shell responds, `dmesg`, `acpi` and
`uptime` help distinguish kernel identity, active routing and timer progress.
Capture a failure before restarting. Keep raw device reports local.

## Boot and memory discovery

In one Make invocation the ordinary and USB images share a kernel ELF.
The USB hardware check performs discovery, sets up the page tables and
tries [clock calibration](#clock). It draws a static report and halts
before interrupt routing, keyboard setup or timer interrupts.
The keyboard check skips calibration entirely.

Limine base revision 4 maps the ACPI tables. Check the entire span against
the memory map before reading even a header. Bound lengths, verify checksums
and walk the XSDT or RSDT. The MADT supplies processor counts, controller
addresses and ISA overrides. The FADT can advertise an i8042. We
support up to eight I/O APICs and require the timer and keyboard to share
one for APIC routing.

The allocator uses a bitmap over up to 512 usable runs, skipping holes.
Reserve the bitmap at the start of the largest run before issuing any
ownership tokens. The `protect` command checks the live root. `make smoke`
and `make usb-test` verify that the frames retained after the scratch test
account for exactly the page tables and heap. Host tests cover exhaustion,
permission bits, large-page boundaries, invalid ranges and reuse.

## Address space and stack protection

RealOS starts on a linked 512 KiB stack, loads its own GDT, TSS and IDT,
then reads firmware tables while Limine still maps them. Only the decoded
platform data is used after switching roots. Build a fresh four-level
tree with supervisor pages. Code is read/execute and writable memory is
non-executable. Constants, boot requests, the IDT, the boot CPU's GDT
and TSS, and loader memory become read-only. Leave the low half empty.
Omit the entire kernel image from the physical direct map to avoid
aliasing code and stack guards.
Use 2 MiB leaves for aligned RAM runs and 4 KiB pages for edges and devices.
Keep framebuffer caching consistent with the handoff. Map the controller
window uncached only for APIC setup.

Check all kernel pages, the active framebuffer base and the guard gaps
before loading CR3. Flush global translations when switching. The page
table frames themselves remain writable to the kernel for later mappings.
Loader memory remains reserved. No heap, secondary CPUs or user address
spaces participate in this transition. The heap is mapped afterwards,
then the other CPUs' stacks, before any [other CPU](#processors) uses
these tables.

Seven unmapped pages border six stacks, with neighbors sharing one guard.
Separate 32 KiB stacks receive double faults, page faults, NMIs and machine
checks via the CPU interrupt stack table. A sixth stack runs the final
reporter. Only the CPU [elected to report](#crash-reports) switches to it. Guards become active at the root switch and catch accesses to the
guard pages. A jump over an entire guard can still corrupt adjacent memory.
Each other CPU has its own kernel and interrupt stacks between guards in
a [separate window](#stacks-and-descriptors). Each [thread](#threads)
other than the shell has a 64 KiB stack between guards in a window of
its own. `protect` checks them too.

## Clock

The first use of the clock is a boot check. If the timer interrupt never
arrives, the kernel still needs a way to stop waiting. Later, a program
waiting for input should let the CPU sleep without losing track of time.
The boot CPU reads the time stamp counter (TSC). A separate
[wake timer](#wake-timer) interrupts the CPU at a deadline. Delaying or
missing that interrupt never changes the measured duration.

### Processor and time source

[Processor detection](../src/cpu.rs) respects each CPUID leaf limit.
The kernel names a missing long mode, NX or TSC feature before its first
TSC read. The page-table switch also checks four-level paging, write
protection and NX enablement. In `cpu`, `Switched on` comes from control
registers and MSRs. `Present` includes capabilities with no enable bit.
The instruction flags describe hardware support alone.

The [kernel clock](../kernel/clock.rs) captures the epoch after the
processor check, then establishes the rate after switching page tables.
The rate belongs to the counter. A CPU changing its execution speed need
not change the TSC rate.

1. CPUID leaf 15h supplies crystal Hz times numerator divided by
   denominator. Require both ratio fields. Only on Intel with a valid
   ratio and no crystal frequency, allow the base MHz from leaf 16h as
   a labeled estimate. Reject rates outside 100 MHz to 10 GHz as suspect
   input for this PC class. These bounds never supply a missing rate.
2. Check the rate against the ACPI high precision event timer (HPET).
   Validate the table, register address and counter period. Use the low
   32 bits over a short window and account for wrap. Start a stopped
   block only if no comparator interrupt or legacy takeover would be
   enabled. Restore its enable state even on failure.
3. If HPET is missing or unusable, count down PIT channel 2 with the
   speaker muted. Leave channel 0 for normal interrupts. Restore the
   speaker and gate controls after the probe. A low output followed by a
   rise after loading both bytes distinguishes a countdown from stale
   status. The probe owns channel 2 and leaves it in mode 0.
4. Use the CPUID rate if the measured range contains it. If they
   disagree, prefer the repeatable measurement and show both rates.
   Without a measurement, flag a usable CPUID rate as unconfirmed. With
   neither source, or a TSC that fails to advance, leave the clock
   unavailable. The USB report can explain this before interrupt setup.
   The shell stops with a diagnostic because device deadlines need time.

[Measurement bounds](../src/clock.rs) include the cycles bracketing each
read or write and one reference tick of quantization or load phase.
Serializing CPUID instructions surround the calibration TSC reads. Three
roughly 10 ms trials must have a common interval. At least two must
individually bound the midpoint within 1,000 parts per million on either
side, as must their intersection with the remaining trial. That uncertainty
amounts to about 5 ms over a five-second controller wait, half a tick of
the old time base. This is a check on sampling error. It cannot establish
the reference oscillator's accuracy or detect two clocks drifting together.
The nominal picoseconds per count in `cpu` describe the scale of the TSC.
Actual read resolution can be coarser.

### Callers and failure behavior

Use an `Instant` for an absolute deadline and `Duration` for an interval.
Divide whole seconds and the remainder separately, round down to
nanoseconds, saturate on overflow and clamp stale readings to the latest
instant. Early crash reports omit elapsed time until a rate is available.
NVMe and power waits poll once more at the deadline. Each reference probe
has a separate read limit. If the calibrated clock later stops advancing
for 65,536 consecutive polls, a timed wait reports a clock failure.
This guard has no conversion to seconds.

`flight` keeps its existing 20 ms frame interval, preserves the next
deadline across small delays and skips accumulated frames if necessary.
It [waits](#waiting) for a key or that deadline. Other CPUs read the
same calibrated counter, and startup [checks that they agree](#clock-agreement).
A missing invariant flag is visible in `cpu`.
A boot measurement cannot rule out later rate changes or suspend effects.
Check these before relying on resume.

### Evidence

Host tests cover CPUID limits, missing features, control bits, bad ACPI
tables, noisy or stuck counters, rollover of the HPET low word, stale
reads, deadline overflow and decades of elapsed time.
In QEMU, bracket each `uptime` read with host monotonic timestamps around
the Enter key and the reply. The two brackets give bounds on elapsed
time. Allow 1 ms for truncation and, for the separate CMOS comparison,
one second for its precision plus the observed separation of commands.
Exercise both references. Remove the PIT from the PIC shell to check the
boot timeout and remove both references to check the report.
See the [hardware sources](REFERENCES.md#processor-startup-and-timekeeping).
The owner reported a [passing Dell test](#hardware-record) on b0053.
The selected calibration source and rate were not recorded.

## Interrupt delivery

The shell uses the local APIC mode Limine leaves. The [processor
request](#startup) asks Limine to enable x2APIC where the processor
supports it, so QEMU guests run in x2APIC mode and `-cpu max,-x2apic`
tests xAPIC. Route only the keyboard, with a
physical destination ID below 255, and let the local APIC timer wake the
CPU. Keep the PIC masked during APIC use. Before committing either route,
an unsupported configuration can select the PIC if ACPI advertises it or
platform discovery failed on this PC target. That includes a local timer
that cannot be measured. The timer is chosen before LINT0 is masked, and
a failure restores the spurious-vector register, so the legacy virtual
wire still delivers PIC interrupts. `irq=pic` explicitly selects the
fallback. `irq=apic` turns failure to prepare APIC routing into a
diagnostic. Once committed, arm the local timer for 1 ms twice and
require each interrupt within two seconds of monotonic time. This
catches a missing interrupt before the first idle halt. A timeout stops
the kernel with a report naming the controller and timer mode. Avoid
live rerouting after a failure.

The APIC path never uses the PIT. Its I/O APIC pin stays masked if it
shares the keyboard's controller, and channel 0 is left in mode 0 without
a count, which produces no edges. A guest without a PIT boots normally.
The PIC path still programs the PIT for 100 Hz and requires two ticks
within two seconds. `make crash-test` boots that path without a PIT to
keep a real failed delivery.

IRQ1 is the only producer of scan codes in the shell queue. The
foreground is the only consumer. A [wait](#waiting) checks the queue with
interrupts disabled, followed by `sti` and `hlt` together when idle to
avoid missing a wakeup. Preserve that ordering or revisit the design when
adding more CPUs or tasks.

Vectors 32 and 33 serve ISA IRQs 0 and 1 through either controller, 39
the PIC's spurious IRQ 7, 0xF0 the local timer, 0xF1 a wakeup from
[another CPU](#jobs-and-wakeups) and 0xFF the local APIC's spurious
interrupt. Any other vector produces a fatal report. NMIs are always
fatal, because the [crash reporter](#crash-reports) uses them to stop
other CPUs.

## Waiting

The shell, the editor, confirmations, `keytest` and `flight` all wait
through [one loop](../src/wait.rs). A caller asks for the next scan code,
either with no time limit or until an absolute deadline. With interrupts
masked, the loop takes a queued byte, or reads the clock and returns at an
expired deadline. Otherwise it arms the wake timer, reads the clock again
and blocks the shell's [thread](#threads). The CPU runs other threads, or
its idle thread halts with `sti` and `hlt`. After every wakeup the loop
starts over. Before returning it disarms any timer it armed. A wait
without a deadline arms nothing, so no timer runs while the prompt is
idle.

A timer interrupt only lets the scheduler look at the clock. Its handler
counts, wakes threads whose deadlines have passed, ends a slice that ran
out and acknowledges. The clock decides whether a deadline has passed,
and a queued key wins
over an expired deadline. An early wakeup, a wakeup caused by another
interrupt and a timer interrupt raised just before disarming are therefore
harmless. The last of these arrives after the wait and runs only the
handler. Input stays ahead of animation. `flight` handles every queued key
before it draws a due frame.

The loop is the single-CPU form of the [wait and notification
primitive](ARCHITECTURE.md#interprocess-communication). Masked interrupts
act as its lock. Blocking hands the CPU to the scheduler, and arming
records the thread's deadline in its CPU's scheduler, which programs the
timer. The rule stays the same. Check readiness and register the wakeup
under the lock, then sleep and check again. The shell registers as the
keyboard's reader before it checks the queue, and IRQ1 wakes the
registered reader after queuing a byte.

### Wake timer

RealOS chooses the local timer from processor capabilities while it
prepares APIC routing.

- **TSC deadline.** If CPUID.01H:ECX[24] reports this mode, the timer
  compares the TSC with IA32_TSC_DEADLINE. [`Counter::reading_at`](../src/clock.rs)
  converts a deadline to the first TSC reading whose instant reaches it,
  so the interrupt never comes early. Writing zero disarms the timer, so a
  computed reading of zero becomes one, which is already past and fires
  at once. After switching the LVT to this mode, an MFENCE orders the
  xAPIC write before later MSR writes, as the SDM's TSC-deadline section
  requires. The mode needs no calibration. Linux turns it off for some
  Haswell to Kaby Lake processors with early microcode. Those predate
  the supported hardware, and RealOS keeps no such list.
- **One-shot.** Otherwise the countdown runs at the APIC bus or crystal
  clock divided by 16, as in Linux. RealOS measures it against the
  calibrated TSC, so the TSC remains the only time base. A first 1 ms
  pass is discarded. In QEMU its readings were 15 to 30 µs wide while
  the emulator translated new code. Then 10 ms trials run until the
  latest three agree and two of them are within 1,000 ppm, for at most
  six trials. That takes about 30 ms on a quiet machine and about 61 ms
  at most. If the timer does not count or the trials never agree, a
  PC-compatible machine uses the PIC instead. Each wait loads the count
  for its remaining time at the [interval's upper bound](../src/timer.rs),
  plus one count because the first count can end immediately. A timer
  whose true rate lies in the interval therefore never fires early. It
  fires late by at most the interval's relative width plus two counts.
  QEMU's timer measured about ±20 to ±60 ppm with 16 ns counts. A wait
  longer than the 32-bit count can hold expires early and the loop arms
  the timer again.

`acpi` names the timer and counts its interrupts. In QEMU:

```
Active IRQs  x2APIC + I/O APIC
Wake timer   Local APIC one-shot, 62499827 Hz +/- 22 ppm
Timer IRQs   2 local APIC, 0 PIT
```

The two interrupts come from the boot check. The count stays there while
the prompt is idle and rises by about one per frame during `flight`.

RealOS idles with `hlt` alone, which requests C1. Without ARAT
(CPUID.06H:EAX[2]), Intel documents that the local timer may stop in
deeper C-states, and Linux backs it up with another timer only for those
states. Deeper idle states will need ARAT or another wake source. Each
CPU has its own local timer in the mode the boot CPU chose. Today only
the shell arms one after startup.

### Evidence

Host tests check that a deadline reading is the first to reach each
instant across rates, bases and decades. Countdown trials must bound the
true rate and reject a stopped counter. The window must outlive disturbed
trials, and counts must never expire early and must saturate in the
register. A simulated CPU with masked interrupts sends a key at every step
of the loop, with deadlines before, at and after it. It uses exact, early
and short one-shot timers, a TSC deadline and a periodic tick. Each key is
returned exactly once and promptly. No wait ends before its deadline or
halts with no wakeup coming. Each returns with its timer disarmed, and
unrelated or stale interrupts end nothing. Removing the arm or the disarm,
checking the deadline before the queue or returning on any wakeup each
fail several of these tests.

`make smoke` reads the timer interrupt counts while the prompt sits idle
for over a second, before and after `flight`. QEMU's own local APIC state
shows a zero initial count. The stars move without typing, and Esc returns
to a live prompt. The same checks pass with the PIT removed and, under
KVM, with the TSC deadline. QEMU 11.1.4's TCG cannot offer the TSC
deadline, so every other guest uses the one-shot timer. `make usb-test`
repeats the idle and flight checks with eight CPUs and flies on the PIC
shell, whose PIT still ticks. `make crash-test` masks the local timer
after the commit to check its report and boots the PIC shell without a
PIT. The smoke suite also boots in xAPIC mode. The [b0053 Dell test](#hardware-record)
passed according to the owner. The timer mode and counts are unknown.

## Sharing

Every CPU Limine starts runs kernel code, as described in
[processors](#processors). Each piece of shared state therefore has an
owner or a lock, recorded here and beside the code, following the
[concurrency rules](ARCHITECTURE.md#concurrency). An owner is preferred
where one is natural. Rust's borrow rules then enforce it.

| State | Reached by | Protection | Changes when |
| --- | --- | --- | --- |
| [Kernel heap](#kernel-heap) | Any code outside interrupt handlers | `Lock` | |
| Frame pool and page tables | The boot CPU, through `&mut Memory` | Owner. Other CPUs' stacks are mapped before release, and the release alias is removed before any other CPU loads the tables. While they run, mappings may only be added | Removing or restricting a mapping needs a TLB shootdown |
| Serial port | Any code outside interrupt handlers | `Lock` for each record. The crash reporter bypasses it | |
| CMOS index and data | `date` | `Lock` for each access pair | |
| PCI configuration ports | Storage | `Lock` for each access | |
| Keyboard queue | IRQ1 produces and the shell thread consumes, both on the boot CPU | One producer and one consumer. Masked interrupts while [waiting](#waiting). The reader registers on a doorbell, which IRQ1 rings | The shell moves to another CPU. The doorbell already orders both sides |
| Keyboard controller ports | Setup, then IRQ1. Restart writes one command | Owner: IRQ1 after setup. The restart command reads nothing back | |
| Framebuffer | The console, lent to `flight` | Owner. The crash reporter takes over | A compositor owns it |
| Local APIC and its timer | Each CPU's waits and startup. The boot CPU sends IPIs | Per-CPU registers. Mode and rate are written before other CPUs start their timers | |
| I/O APIC, PIC and PIT | Interrupt setup with interrupts masked. Handlers acknowledge the PIC | Boot setup | Drivers change routes at run time |
| Descriptor tables | Each CPU at entry | Per-CPU GDT and TSS, written before release. The IDT is shared and read-only | |
| Entry and interrupt stacks | Each CPU | Per CPU, between guards. Interrupts run on the interrupted thread's stack | User mode needs the TSS to name the running thread's stack |
| Thread table | The scheduler, interrupt handlers, `threads` and the crash reporter | A slot is claimed by compare-exchange. Its fields are atomics, except the saved stack pointer, which only the switch that owns the thread touches | Threads move between CPUs |
| A CPU's scheduler | That CPU's switches and interrupts, and wakeups | `IrqLock` named Run queue, a leaf | Other CPUs schedule threads |
| Thread stacks | The thread in that slot | Owner. Mapped once, reused by the next thread in the slot | Unused stacks are unmapped after a TLB shootdown |
| Reporter stack | The elected reporter | [Election](#crash-reports) before use | |
| CPU list and blocks | Any CPU and the crash reporter | Published once before release. Other CPUs touch only a block's atomics, doorbell and mailbox | |
| A CPU's mailbox | The boot CPU posts and other CPUs take | Senders take turns with a `Lock`. One slot with tickets | A run queue per CPU, as on the boot CPU |
| Clock | Any context | Published once. Readers keep an atomic maximum. Startup [checks agreement](#clock-agreement) | |
| Crash state | Failing CPUs | Atomics. Stop requests arrive by NMI | |
| Data disk and files | Storage, held by the shell | Owner | Driver threads |
| Power and reset ports | `shutdown` and `reboot` | Owner | Other CPUs stop first |
| Boot stage, interrupt and overflow counts | Boot, handlers and reports | Atomics | |

The HPET and PIT channel 2 serve calibration on the boot CPU only, before
interrupts start.

### Locks

[src/lock.rs](../src/lock.rs) provides a spinlock that owns its value
and lends it through a guard. `Lock` leaves interrupts alone. It suits
state no interrupt handler touches. `IrqLock` masks local interrupts
before it takes the lock and restores the previous state on release, for
state a handler on the same CPU may take. Each CPU's run queue is an
`IrqLock`, because the timer and keyboard handlers wake threads. Every
other kernel lock is a `Lock`.

Holding any lock disables [preemption](#preemption-and-locks), so a
holder cannot be switched out while others spin for it.

Each lock records its holder's CPU number in one atomic word, which is
also the lock itself. It rejects the reserved free value before acquiring,
so even a faulty CPU number provider cannot hand out two guards. A CPU
that finds its own number there was interrupted while holding the lock
or is taking it again. Spinning would never end, so the lock panics at
the caller with the lock's name. A lock held by another CPU is waited
for. The kernel reads its CPU number from
the [per-CPU block](#stacks-and-descriptors) through GS.

Holders never wait for input or sleep. A thread that tries to block while
holding either kind of lock panics. Port-pair locks cover one access, not
a whole reading. The date still comes from two identical snapshots.

The serial lock covers one formatted record, so lines from different
CPUs stay whole. A real UART sends about one byte every 87 µs at
115,200 baud, so a record can hold the lock for milliseconds. It leaves
interrupts enabled so typing still reaches the queue.

Lock order: the serial lock may be held while the heap lock is taken,
because formatting a record may allocate. The heap, CMOS, PCI
configuration and run queue locks are leaves. Nothing is locked while one
is held.

### Crash reports

The first CPU to fail reports. [src/stop.rs](../src/stop.rs) elects it
with one atomic swap before anything uses the single reporter stack. A
panic elects on the panicking stack. An exception elects on its entry
stack, below the saved frame. Every other failing CPU acknowledges and
halts with interrupts masked. A second failure can therefore never
interleave its report with the first, as with `panic_cpu` in Linux
[panic.c](https://github.com/torvalds/linux/blob/v6.18/kernel/panic.c#L301-L316).

The reporter then waits for the other online CPUs to acknowledge, for up
to a second, as Linux's
[native_stop_other_cpus](https://github.com/torvalds/linux/blob/v6.18/arch/x86/kernel/smp.c#L149-L242)
does. It reports how many did not stop. It takes no locks, because a
stopped CPU may hold one. It writes serial output directly, draws on a
new framebuffer descriptor, never allocates and reads the clock through
atomics. A CPU spinning with interrupts masked can only be stopped by an
NMI, so the request is an NMI to each CPU that has joined. Linux falls
back to NMIs after a stop interrupt. RealOS has no other use for NMIs,
so it starts with them. The CPU's NMI handler loses the election and
stops. Other CPUs are released before the clock is calibrated. Until
then the wait is bounded by 2^30 TSC counts, about a third of a second
at 3 GHz and a second at 1 GHz. Both waits measure elapsed counts on the
reporting CPU. An offset between CPUs cannot extend the wait, and 65,536
identical counter readings end it even if the counter stops. The report
names the CPU and says how many others stopped, or in gold how many did
not. A reporter that fails again stops its own CPU, and its report stays
incomplete.

A CPU joins before it runs code a reporter may need to stop. Joining and
the election form a pair of sequentially consistent stores and loads, as
in the [doorbell](#waking-another-cpu). Either the reporter sees the CPU
online and interrupts it, or the joining CPU sees the report and stops
itself.

### Waking another CPU

Masking interrupts only holds off producers on the waiting CPU. When an
event can come from another CPU, the waiter needs a
[doorbell](../src/wait.rs). The waiter announces itself before its last
check for an event. The producer publishes, then rings, which returns the
CPU to interrupt if one may be halted. A sequentially consistent fence
orders each side's two steps, so either the check sees the event or the
producer sees the waiter. Interrupts stay masked from the check to
`sti; hlt`, so a wakeup that arrives first still ends the halt.

The keyboard wait keeps masking, because IRQ1 is routed to the boot CPU,
where the shell runs. [Idle CPUs](#jobs-and-wakeups) use a doorbell, and
threads in v0.4 will block by the same rule.

### Evidence

Host tests run eight threads that take a lock 20,000 times each and an
allocator shared by eight threads, which mark every granule they receive.
A simulated CPU shows that `IrqLock` defers a handler until release and
that `Lock` panics when a handler takes it. In each of 200 rounds, eight
simultaneous failures elect one reporter and every other CPU stops. A
CPU that never stops is reported once the wait ends. A model of two CPUs
runs all 65,536 schedules with the real doorbell and always delivers the
event. Checking before announcing loses a wakeup in that model. Two
threads exchange 20,000 events, parking as a halt and unparking as the
wakeup interrupt. Seven deliberate bugs each fail a test, and none hangs:
no exclusion, an `IrqLock` that leaves interrupts enabled, every failure
reporting, an unbounded wait, a lost acknowledgment, a doorbell that never
rings and a waiter that never announces itself.

In QEMU, `make crash-test` faults after a completed report. That CPU
stops without a second report and the screen stays unchanged. If every
failure won the election, the fault would draw its own report and the
case would fail. [Processor evidence](#evidence-3) repeats the lock and
heap tests on guest CPUs and stops them with NMIs.

## Processors

Limine starts every CPU that ACPI enables and parks each one until the
kernel writes an entry address. [cpus.rs](../kernel/cpus.rs) releases
them, gives each its own state and starts its timer. The `cpus` command
lists what each CPU is doing.

```
Processors   8 enabled in ACPI, 8 started, 8 online, 7 idle
CPU  APIC  Timer IRQs  Wakeups  Jobs  State
  0     0           2        0     0  this CPU
  1     1           2        3     3  idle
```

`cpus test` repeats the [host sharing tests](#evidence-2) on every
online CPU. They contend for a lock, allocate and check heap blocks,
compare clocks and wake each idle CPU 100 times. The heap check adds
the number of damaged blocks returned by the boot CPU and each worker.
It requires zero errors and the same number of live bytes before and
after. A missing result fails the check. If startup left CPUs offline,
the command names how many it could test.

The hardware report, the keyboard check and the PIC shell leave the other
CPUs parked by Limine. They run on one CPU as before. On the PIC path the
local APICs cannot interrupt the boot CPU, and its PIT tick serves only
that CPU. `cpus` then reports the parked count.

### Startup

[Limine's multiprocessor request](REFERENCES.md#processor-startup-and-timekeeping)
starts the CPUs in turn before the kernel runs. Limine sends INIT, waits
10 ms and sends two startup IPIs to each, as the SDM's MP initialization
protocol describes. It waits up to a second for each CPU and lists only
those that arrived. Each parked CPU polls its record on Limine's page
tables and stack. With MONITOR and MWAIT it sleeps in MWAIT. Otherwise
it spins.

The request sets Limine's x2APIC flag. Without it, Limine returns a CPU
that firmware left in x2APIC mode to xAPIC, and stops if firmware locked
x2APIC. Some firmware locks it when interrupt remapping is enabled. With
the flag, Limine enables x2APIC where the processor supports it, unless
the ACPI DMAR table opts out. Every CPU then uses the same mode, which
the kernel checks.

A spinning CPU costs power, and under a hypervisor it costs host time.
QEMU 11.1.4 offers no MONITOR to KVM guests with `-cpu max`. With eight
virtual CPUs on a 14-thread laptop, seven spinning CPUs disturbed the
boot CPU's HPET and PIT trials, and calibration failed. Two to six CPUs
worked. Passing MWAIT through with `-overcommit cpu-pm=on` did not help,
because a virtual CPU waiting in MWAIT still holds its host thread.
RealOS therefore releases the CPUs as soon as its page tables and heap
exist, before calibration. A released CPU needs no clock to reach its
halt, and a halted virtual CPU gives its host thread back.

The hardware report leaves them parked, so the same disturbance remains
there under KVM. With eight CPUs its calibration failed in two of four
runs, and the report explained the failure as designed. TCG guests and
the 14-CPU KVM run calibrated. The Dell's processor offers MONITOR, so
Limine should park its CPUs in MWAIT. The next hardware session checks
the report's calibration there.

1. The boot CPU maps each CPU's [stacks](#stacks-and-descriptors) and
   prepares its block, GDT and TSS. It publishes the list of blocks.
2. Limine's records live in bootloader memory, which the kernel maps
   read-only. The boot CPU maps the records' pages writable at a
   temporary address. For each CPU it writes the block's address to the
   record's `extra` field and then the entry address, as the protocol
   requires. It removes the mapping and invalidates it before any other
   CPU can use these page tables. No TLB shootdown is needed.
3. It publishes the kernel's page tables. A released CPU first sets its
   GS base to its block, then waits on Limine's page tables until it sees
   the kernel's. It uses no stack until it switches, because the kernel
   maps Limine's stacks read-only. As on the boot CPU, the switch
   clears CR4.PGE while replacing CR3 to discard global translations
   the loader might have left behind.
4. The CPU loads its own descriptors and joins the [stop
   protocol](#crash-reports). It enables its local APIC with the timer
   masked and checks that its APIC ID matches Limine's. It then halts in
   its [idle loop](#jobs-and-wakeups) with no timer armed.

The bootloader-reclaimable memory that holds the records and parked
stacks stays reserved. A CPU Limine never released still uses it.

Once the boot CPU's own timer works, it sends each CPU a first job.
That job starts the CPU's timer in the boot CPU's mode and requires two
interrupts within a second each. Both the timer deadline and its timeout
use the local counter with the calibrated rate. Feeding an unchecked
CPU's TSC into the shared clock could move time forward for everyone.
A second job checks the CPU number, APIC ID and wakeup interrupt. Only
the boot CPU can mark a CPU online, after both jobs pass. A timed-out
job finishing late cannot change the online set. The online CPUs then
[check their clocks](#clock-agreement).

The boot CPU gives all released CPUs one two-second window to arrive.
It abandons a CPU that never entered the kernel, and that CPU halts
if it arrives later. A CPU that entered the kernel and reached its idle
loop is ready for the startup jobs. A failed CPU stays out of ordinary
work. The `cpus` command shows the reason.

### Stacks and descriptors

Each CPU's block holds its number, APIC ID, stacks, state, doorbell,
mailbox, counters, GDT and TSS. GS holds the block's address from the
CPU's first instruction in RealOS. The boot CPU's block is static, and
`_start` sets GS before `kmain`. Descriptor loads leave GS alone, because
loading the selector clears the base. There is no `swapgs`, since no
code runs in user mode yet. Protected programs in v0.5 need it at every
entry from user mode.

The shared IDT and boot CPU's GDT and TSS are mapped read-only.
Other CPUs' GDTs and TSSs live in their writable heap blocks. The CPU
sets its TSS descriptor's busy bit when it loads the task register.
`protect` distinguishes the read-only tables from these per-CPU blocks.

The other CPUs' stacks live in their own window. Each CPU has a 256 KiB
slot by number. The slot holds a 64 KiB kernel stack and four 32 KiB
stacks for double faults, page faults, NMIs and machine checks, with an
unmapped page before and after each. That is 48 frames per CPU, never
freed. The IDT and the single reporter stack are shared. The first slot
holds the temporary release mapping, which is gone before other CPUs
use these tables.

The 64 KiB kernel stack serves only the idle loop and short jobs. The
boot CPU keeps its 512 KiB stack for the shell thread. Other
[threads](#threads) have their own guarded stacks. Once other CPUs
schedule threads, each CPU's kernel stack runs only its idle loop.

### Jobs and wakeups

An idle CPU waits through the same [loop](#waiting) as the shell. Its
event is a job in its [mailbox](../src/mailbox.rs) rather than a key,
and it waits without a deadline, so no timer runs. It announces itself
on its [doorbell](#waking-another-cpu) before checking the mailbox. A
sender posts a job, takes a ticket, rings and sends a fixed IPI on vector
0xF1 if the CPU may be halted. The handler counts and acknowledges, then
lets the scheduler switch if a thread was woken. Jobs
run with interrupts enabled and return one word, which the sender
collects with its ticket. A sender waits for an answer for a bounded
time. The boot CPU is the only sender. The mailbox lock covers posting
a job. A new post after completion can replace an uncollected result,
so a second sender would need ownership through collection.

IPIs always name one CPU. Broadcast shorthands are never used, because a
CPU still parked by Limine has no RealOS interrupt table. In xAPIC mode
the sender masks interrupts while it writes the two command registers
and waits a bounded time for the previous IPI to be accepted. If the
register stays busy, the sender restores interrupts and fails before
publishing a ticket. That avoids stranding work or retracting a job a
receiver already saw. x2APIC sends with a single register write after
an MFENCE and LFENCE order the preceding stores. Both paths reject
broadcast destinations.

The mailbox is a stand-in for scheduling. Threads in v0.4 replace jobs
with run queues, and the same doorbell rule wakes an idle CPU when its
queue changes.

### Clock agreement

Each online CPU spends 20 ms of its own elapsed time sampling its TSC
under a shared lock, following Linux's `check_tsc_warp`. Using a single
absolute deadline from the boot CPU would let a CPU whose clock is
ahead skip the entire check. Each serialized sample is compared with
the preceding sample. The largest backwards step is recorded in counts.
To give other CPUs a turn, the last reader waits up to 1,000 pause
instructions before trying the lock again.

Every CPU must read on both sides of a reading by another CPU. A missing
participant, stalled clock or failed job makes the result incomplete.
The boot log and `cpus test` report agreement only when coverage is
complete and no backwards step was observed. This is a sample of clock
ordering. It cannot bound all future drift or prove exact synchrony.

The monotonic clock keeps an atomic maximum to clamp stale readings.
It cannot correct skew. A disagreement or incomplete check is diagnostic
while only the boot CPU schedules deadlines. Before migrating threads
in v0.4, choose how to correct offsets or keep threads on their CPU.

### Evidence

Host tests cover the lock's holder, the stop protocol and the mailbox.
A lock held by this CPU panics, and one held by another thread is waited
for. Eight CPUs fail together in each of 200 rounds and one reports. A
CPU that joins during a report stops in each of 500 rounds. A reporter
counts a CPU that never stops and never waits without peers. The mailbox
takes one job at a time and returns each of 20,000 results to a sleeping
owner. Paging tests remove only whole ranges of small pages. Three
deliberate bugs in the stop protocol each fail a test.

`make smoke` boots one CPU, two, eight and four in xAPIC mode under TCG,
and eight under KVM when available. Each CPU logs tagged work after an
IPI woke it. The clocks agree and `cpus test` passes. The frame count
includes the stacks, and an idle prompt still arms no timer.
`make usb-test` brings eight CPUs online from the USB image.
`make crash-test` panics on the boot CPU and on another CPU, with four
CPUs. Each time the other three stop. A CPU that ignores its NMI is
reported in gold. A real NMI reaches all four, one reports and the rest
stop. Without a clock, the boot CPU stops three halted CPUs before
calibration.

Four diagnostic guests check the failure paths. One changes one byte in
each of two owned heap blocks, on CPU 0 and CPU 2. Another has CPU 3
finish without sampling its clock. A third advances CPU 2's simulated
TSC by 2^36 counts. Each must cause `cpus test` to fail for the correct
reason. The fourth simulates a busy xAPIC command register for CPU 1 and
masks CPU 2's timer. Both stay offline and CPUs 0 and 3 still pass the
sharing checks. Fault injection is compiled out of the regular image.

The owner reported that the [b0053 Dell test](#hardware-record) passed.
The exact CPU and wakeup counts are unknown. Hardware cases still to
test include locked x2APIC, a CPU that never arrives and a failed timer.

## Threads

[kernel/threads.rs](../kernel/threads.rs) runs preemptible kernel
threads on the boot CPU. This is the first half of [step 5](ROADMAP.md#next-task).
Other CPUs still take jobs from their mailboxes until they get run
queues of their own. The shell is a thread. Three test commands start
threads: `spin` busy ones, `nap` ones that sleep briefly every slice and
`park` ones that wait until stopped. `threads` lists every thread and
`stop` ends one. This table comes from QEMU about two seconds after
`spin 2`, `nap 2` and `park 1`:

```
Threads      7 of 128 slots    slice 10 ms
 ID  CPU  State     CPU time    Runs  Preempted        Work  Name
  1    0  running      0.031 s     162          0              shell
  2    0  idle         0.429 s      29          0              idle
  3    0  ready        1.524 s     186        186      191888  spin
  4    0  ready        1.523 s     186        186      192148  spin
  5    0  ready        1.432 s     201         35      183819  nap
  6    0  ready        1.443 s     196         28      186690  nap
  7    0  waiting      0.000 s       1          0              park
```

`Runs` counts switches to a thread and `Preempted` counts how often its
turn ended while others waited. `Work` counts passes over the thread's
own 4 KiB buffer. `waiting` means blocked without a deadline and
`sleeping` blocked with one. The idle thread's time includes the
moments before the test threads started.

### Table and stacks

A thread occupies one of 128 slots in a static table. The capacity has
no external source. It is enough for the shell, an idle thread on each
CPU and test work. It keeps scheduling free of allocation, including in
interrupt handlers, and lets `Memory` track mapped stacks in one word.
Raise it when a use needs more. Each thread gets a 64-bit ID that is
never reused, so a stale ID cannot name a later thread in the same slot.

Each slot owns 128 KiB of a 4 GiB window below the CPU slots: an
unmapped guard page, a 64 KiB stack and unmapped pages to the next slot.
That matches the other CPUs' kernel stacks. Interrupts and the scheduler
run on the interrupted thread's stack. A slot's stack is mapped when a
thread first needs it and stays mapped for the next thread in that slot,
so `memory` reports a stable `Thread stacks` count. Unmapping would need
every CPU to flush its TLB. Return unused stacks once a TLB shootdown
exists for [protected programs](ROADMAP.md#v050-protected-programs).
The shell keeps the boot CPU's 512 KiB stack and its guard. A thread
that overflows reports `Thread stack guard hit`, and every crash report
names the running thread.

### Switching

`switch_stacks` pushes the callee-saved registers, saves the stack
pointer in the thread's slot, loads the next thread's pointer and pops
its registers. The kernel target enables no SIMD or x87 registers, so
there is no other state to save. Programs with floating point will need
their state saved at the user boundary. Interrupts stay masked across
the switch. A new thread's stack starts with zeroed registers, its slot
number and the address of the entry code, which unmasks interrupts and
calls the thread's function. A thread cannot free the stack it runs on,
so the next thread releases an exited one right after the switch.

### Scheduling policy

Each CPU that schedules owns a `Core` from [src/sched.rs](../src/sched.rs),
behind its `IrqLock`. It holds each thread's state, virtual time and
deadline. The kernel tells it about wakeups, blocks, deadlines and the
clock, and it answers which thread runs and when the timer must fire.
Plain logic with fixed arrays keeps it testable on the host. The owner
approved this policy as an interim one: running woken interactive
threads first, and 10 ms slices. Neither value is a performance target.
See the [decision log](ARCHITECTURE.md#decision-log).

- **Equal shares.** A thread's virtual time is the CPU time it has used
  on this CPU. The CPU runs the ready thread with the least, first come
  first served among equals. A turn lasts until the thread blocks, or
  for one slice while another thread is ready. The CPU then chooses
  again, and the running thread keeps the CPU if it still has the least.
- **Joining and waking.** The CPU tracks a floor, the least virtual time
  among its runnable threads. A new thread starts at the floor. A woken
  thread keeps its virtual time but is raised to at least the floor less
  half a slice. Sleeping therefore earns at most half a slice of credit,
  and waking often cannot buy more than an equal share.
- **Wakeups preempt.** A woken thread whose virtual time is below the
  running thread's runs at once, on the way out of the interrupt or call
  that woke it. A thread that runs briefly between long sleeps, like the
  shell waiting for keys, trails every busy thread. A key press therefore
  preempts busy work at once. A thread that has used as much as the busy
  ones waits for its turn instead.
- **Slice.** 10 ms is the PIT period on the PIC path, so both paths
  share one granularity. `Core::start` takes it as a parameter, and the
  kernel passes `SLICE`. Nothing else depends on the value. It bounds
  fairness between busy threads, not input latency. No measurement set
  it.
- **Idle.** The idle thread runs only when nothing else is ready. It
  announces itself on the CPU's doorbell, checks for ready threads and
  halts.
- **Timer.** The timer is armed only for the earliest deadline, or for
  the end of a turn while another thread waits. One busy thread runs
  without timer interrupts, and an idle prompt still arms none.
- **No lost wakeups.** A wakeup for a thread that is running or ready
  leaves a permit, and its next block returns at once. Every wait
  rechecks, so a spare wakeup is harmless and none is lost.

The scheduler guarantees this much. Let *S* be the slice and *D* the
longest delay in ending a turn, from timer latency or a held lock. While
a thread stays runnable, no other thread on the same CPU gains more than
3*S* + 2*D* of CPU time on it, over any interval. With *n* threads
running on that CPU during the interval, the runnable thread therefore
receives at least 1/*n* of the interval's CPU time, less 3*S* + 2*D*.
With 10 ms slices that is 30 ms plus twice the delay, however often
other threads wake. On the PIC path the timer fires only on the PIT's
10 ms tick, so *D* reaches 10 ms there.

The argument rests on two bounds that the host tests check after every
operation. No runnable thread's virtual time trails the floor by more
than half a slice. While another thread is ready, none gets ahead of the
floor by more than a slice and *D*. Between two moments, a thread that
stayed runnable gained exactly as much CPU time as virtual time. Any
other thread gained at most its own gain in virtual time, because a raise
adds virtual time without CPU time. Applying both bounds at each end
gives 1.5*S* + *D* twice.

What the scheduler does not promise:

- **Other CPUs.** The guarantee holds per CPU. No thread runs elsewhere
  yet. Step 5b must balance load before fairness across CPUs means
  anything.
- **Priorities.** Every thread is equal. The shell runs first only
  because it uses little CPU time.
- **Latency.** A woken thread runs at once only when it trails the
  running thread. Otherwise it waits behind threads with less virtual
  time, which the share bound also limits.
- **Starvation by locks or interrupts.** Holding a lock or masking
  interrupts delays a switch. Today's locks are short, and *D* covers
  them.

#### Room to grow

The owner wants the scheduler to balance responsiveness, fairness,
throughput and power efficiency in the long run. The interface between
`Core` and the kernel is a set of events: admit, wake, block, arm,
expire, exit, pick and the timer request. Future policy should change
how `Core` answers those events, not the stack switching or wait code.
Each item below is an expected direction, not a commitment. Each fits
the same events.

- **Weights.** Charging each turn's time scaled by a weight gives
  priorities and proportional shares. The share bound then holds for
  weighted time.
- **Responsiveness.** The wake credit can depend on the thread, such as
  a larger one for input handlers. Bounding the credit keeps the share
  bound.
- **Several CPUs.** Each CPU keeps its own `Core` and floor. A thread
  that moves keeps its distance from the floor, so moving neither earns
  nor loses credit. Balancing chooses which threads move.
- **Throughput.** Longer slices for batch work mean fewer switches. The
  slice is already a parameter.
- **Power.** Timer interrupts are needed only for deadlines and for
  turns that compete for the CPU. Later steps can coalesce nearby
  deadlines, choose idle states by the next deadline and pack work onto
  fewer CPUs.
- **Scale.** Choosing a thread scans 128 slots under the CPU's lock. A
  tree or heap keyed by virtual time can replace the scan without
  changing the interface.

### Preemption and locks

Every lock disables preemption before it spins and enables it after
release. The count lives in the CPU's block. One `inc` or `dec` through
GS changes it, so the thread cannot move between finding the count and
changing it. The count is per CPU, which equals a per-thread count
because a switch happens only at zero. The scheduler panics otherwise.

An interrupt that wants a switch sets the CPU's request flag. The handler
acknowledges the interrupt first, then switches on exit if no lock is
held. Otherwise the last release switches. A thread that blocks while
holding a lock panics, and `make crash-test` checks that report.

### Ownership, stopping and cancellation

The thread that calls `spawn` owns the new thread. Only the owner may
stop it. The shell and idle threads have no owner and cannot be stopped.
The owner approved cooperative cancellation for kernel threads.

- **Stopping.** `stop` sets a request naming the thread's ID and wakes
  it. The thread sees the request at its next check, returns, and Rust
  drops everything it held. The owner waits on the slot's doorbell until
  the slot is released, then reports. It waits at most one second, so a
  thread that never checks cannot hang the shell. A spin thread checks
  after every pass.
- **Blocked threads.** A wait ends with `Wait::Stopped` when its thread
  is asked to stop. The wakeup that delivers the request leaves a permit
  if the thread has not blocked yet, so the request cannot be missed.
  Every later wait by that thread also ends at once, so cleanup cannot
  block forever. A `park` thread waits with no deadline, and `stop` ends
  that wait. Cleanup that must wait, such as for a disk write to finish,
  will need a wait that ignores the request. None exists yet, because no
  thread needs one.
- **Owner exit.** A thread that exits asks every thread it owns to stop.
  Its own owner, or the system if it has none, becomes their owner and
  can stop or wait for them again. The exiting thread does not wait for
  them, so its exit cannot hang. Today only the shell starts threads,
  and it never exits, so no test reaches this path yet.
- **Forced termination.** Protected programs cannot be trusted to
  check for a request. Stopping one will reuse this mechanism at the
  user boundary, where a thread holds no lock and no kernel state is
  half-changed. The kernel sets the request on each of the program's
  threads and interrupts any running user code, by IPI on another CPU.
  A thread in user mode exits when it next enters the kernel instead of
  returning. A thread in a system call has its wait end with
  `Wait::Stopped`, returns to the boundary and exits there. The program's
  address space, handles and mappings are released after its last thread,
  as [handles and object lifetimes](ARCHITECTURE.md#handles-and-object-lifetimes)
  require. Kernel threads stay cooperative, because they may hold locks
  and shared state that only their own code can put right.

### Still to do

Step 5b gives other CPUs run queues and removes the job mailbox. A
wakeup for a thread on another CPU already rings that CPU's doorbell and
sends the wake IPI, but no thread lives elsewhere yet. Moving a thread
with an active deadline needs the [clock agreement](#clock-agreement)
policy decided first. Moving one between CPUs must keep its distance
from the floor. When user mode arrives, each switch must also point the
TSS at the next thread's stack.

### Evidence

Host tests drive `Core` through each rule above. Three simulations run a
CPU with busy threads, threads that sleep briefly every slice and a
thread woken by outside events. They check the share bound over every
pair of 50 ms checkpoints: with 10 ms slices, with timer interrupts
0.5 ms late and with 3 ms slices. Each event-woken thread runs the
moment it wakes. A random test compares 120,000 operations with an
independent model. After each one it checks the following:

- every thread is in exactly one place
- the timer is armed exactly when needed
- the chosen thread has the least virtual time
- both bounds on virtual time hold

Without new wakeups every ready thread then runs. Nine deliberate policy
bugs each fail a test. These include no wake credit, unlimited credit
and a pick that ignores virtual time. The previous policy, which ran
every woken thread first for a full slice, fails all three simulations.
A lock test checks that preemption stays disabled from before the spin
until after release.

`make smoke` lists the shell and idle threads, then runs two spin threads.
Typed input arrives intact with no overflow. `flight` animates without
input, so a sleeping thread wakes on time between slices. Both spin
threads gain work, CPU time and preemptions. `selftest` refuses to run.
`stop` refuses system threads, unknown IDs and IDs already stopped.
After `stop all` the heap returns to its earlier use. A second round
reuses the same stack slots, and the free frame count is unchanged.

The fairness check then runs `spin 1` and `nap 1` for three seconds and
requires the smaller share to be at least half the larger one. For
`b0063` the busy and napping threads got 1.87 s and 1.86 s in QEMU, and
2.11 s and 1.61 s on the PIC path, where naps last until the next PIT
tick. The same check against an image built with the previous policy
measured 0.39 s and 3.34 s, so it would have caught that policy. A `park` thread then shows
as waiting, and `stop` ends its wait and releases its memory. The idle
prompt then arms no timer. With two CPUs, `cpus test` passes while both
threads spin. `make usb-test` repeats the thread checks from the USB
image on eight CPUs and on the PIC path, where the PIT ends turns.
`make crash-test` overflows a thread stack and blocks while holding a
lock. Both reports name the fault thread. Threads have not run on the
Dell yet.

## Hardware self-test

The normal shell's `selftest` combines the checks needed for the
[Dell hardware test](ROADMAP.md#dell-hardware-test). The USB menu's
default hardware check still works before keyboard and timer setup.
The shell command needs both. It has no disk handle, never changes the
firmware clock and never triggers a fault on purpose. The crash and
fault-injection suites run separately in disposable guests.

[kernel/selftest.rs](../kernel/selftest.rs) prints each result as it
arrives, with the same text on serial. The build label, kernel ID,
processor, clock source and rate, usable RAM, interrupt route and wake
timer identify the run. The result stays on screen until Esc. Esc at
the Space prompt leaves without giving a verdict on an unfinished run.

- **CPUs.** Compare ACPI's enabled count with Limine's started count,
  online CPUs and idle workers. Report the first offline CPU. The normal
  shell flags partial startup or an unexpected fallback to the PIC.
- **Timer.** On the APIC path arm three separate deadlines at the same
  interval `flight` uses. Check actual interrupt delivery and show the
  range of waits. The foreground polls with the existing one-second
  startup timeout so a missing interrupt cannot leave the CPU asleep.
  On the PIC path observe three periodic PIT ticks instead. The measured
  times have no speed target.
- **Guards and RAM.** Use the same checks as `protect` and `stress 256`.
  Only the allocator's 256 scratch frames get the test patterns. Release
  them and check the free count. This samples 1 MiB of RAM.
- **Lock, heap, clock and wakeups.** Use the same work and result checks
  as [`cpus test`](#processors). A failed CPU count remains a failure
  even if the online CPUs complete every job. With one online CPU the
  combined sharing row says `SKIP`.
- **Idle, RTC and keyboard.** Ask for Space after a short pause. Count
  timer interrupts across the normal shell wait and dropped scan codes
  during the run. Require the CPU to have actually halted. A Space
  already in the queue prompts another attempt. The APIC path should
  see zero timer interrupts. A countdown would itself require a timer.
  The legacy PIC shell skips the CPU coverage and tickless idle checks.

[src/selftest.rs](../src/selftest.rs) compares uptime through idle with
the change in the [firmware clock](#date-and-time), including midnight.
The two RTC samples have one-second resolution. Bound the expected
change by rounding down the interval between reads and rounding up the
interval around both reads. Skip an unavailable RTC or a wait too brief
to distinguish the clocks. Waiting about five seconds gives several
ticks of evidence without requiring an accurately timed keypress.
A disagreement deserves inspection of both clocks. This test cannot
tell which source drifted.

These checks assume the shell owns the foreground, no other work is
scheduled on idle CPUs and heap use can be compared across the run.
`selftest` therefore refuses to start while background threads exist.
`stop all` ends the ones the shell started. Isolate test allocations
and account for scheduled deadlines and busy CPUs before the test runs
beside other work. The timer check arms its deadlines through the
scheduler, which owns the CPU's timer.

### Saving reports to a USB stick

The owner would like to bring back a file from the Dell instead of taking
photos. RealOS currently relies on firmware to boot from USB and has no
USB storage driver. Once [removable storage](ROADMAP.md#v090-platform-and-input)
supports reliable writes, start with an explicit save action in a working
shell. Let the owner select a destination, review a text report with
the build ID, boot log and test results, and see when it is safe to
remove the stick. Keep identifiers and private data out by default.
Leave existing reports and the boot files intact.

A crash can strand the filesystem lock or the USB driver on a stopped
CPU. Preserve the [crash reporter's](#crash-reports) screen and serial
output first. One option to evaluate is a small, preallocated record
on explicitly prepared media, with a bounded polling path that needs
no heap, normal filesystem locks or other CPUs. If that path cannot
run safely, leave the screen report available. On a subsequent boot,
recognize complete records by length and checksum and offer to export
them. Test interrupted writes, absent or unplugged media and a crash
during normal I/O on disposable images. A full memory dump could include
private documents and would need a separate opt-in. The capture method
and on-disk layout are open.

## Latitude 5520 keyboard handoff

On this Dell, Linux identifies a translated PS/2 keyboard on IRQ1 with
the standard ports even though the FADT 8042 bit is clear. Keep the
automatic report passive with respect to the keyboard. In the shell or
explicit keyboard check, a clear flag permits a bounded handshake on PC-compatible machines only. Reject
floating, inactive or stuck status ports and require repeatable controller
configuration reads before changing the ports. Require a scanning ACK,
allow a stale menu key release, and bound resends. The PC flag is a
heuristic. We do not yet enumerate ACPI namespace devices.

The fourth USB entry tests keyboard input by polling, without enabling
interrupts or starting the timer. Reported scan codes isolate a working
keyboard from later timer and IRQ failures. Esc stops this test.

The APIC shell depends on translated PS/2 keyboard input, the local
timer and working interrupt delivery. Only the PIC shell still needs the
legacy interval timer. No secondary CPU starts.
QEMU has exercised xAPIC and the PIC. The path for firmware that left
x2APIC enabled still needs a test.

## Restart

`reboot` asks before ending the session because RAM files never survive
it. Only Y continues. Esc, Enter or any other key cancels, so a held Enter
from the command line cannot confirm. The shell owns the prompt, method
names and messages. `kernel/power.rs` performs the platform write.

Discovery copies the FADT reset register while the firmware tables are
still mapped. It requires FADT revision 2 or later, at least 129 bytes,
the `RESET_REG_SUP` flag and a nonzero 16-bit port in system I/O space.
Like ACPICA, RealOS writes 8 bits and ignores the bit width and offset
fields, which some firmware fills incorrectly. Registers in memory or PCI
configuration space are reported as unsupported. A missing or unusable
register only changes the `Reset` line in `acpi` and the hardware check.
It never fails discovery or changes interrupt routing.

The default order follows Linux: the ACPI register first, then the i8042
reset pulse (controller command 0xFE). The shell only starts after the
i8042 handshake, so the fallback is always available there. The ACPI write
waits up to half a second. The i8042 path pulses up to five times, waiting
a tenth of a second after each. The [monotonic clock](#clock) bounds both
waits independently of interrupt delivery. If the machine is still running, the shell
says so and the RAM files remain. `reboot acpi` and `reboot i8042` select
a single method so a hardware test can tell which one works.

RealOS does not fall back to a triple fault, EFI runtime services or an
unadvertised write to port 0xCF9. A triple fault would hide which method
failed. EFI runtime calls need mappings the kernel does not create. Port
0xCF9 is chipset-specific unless the FADT names it. Panics, exception
reports and both USB diagnostics still halt with the screen visible.

QEMU covers the ACPI register on q35 (I/O 0xCF9) and the i8042 pulse on
q35 and i440fx. QEMU's i440fx FADT has no reset register, which exercises
the unsupported case. OVMF does not boot with `acpi=off` on either machine,
so platforms without ACPI tables are covered only by host tests. The owner confirmed that b0022 restarted the Dell. The exact reset
path was not recorded. On hardware, the firmware chooses the next boot device. A one-time boot selection may not
persist after the restart.

## Power off

`shutdown` uses the same confirmation as `reboot`, then requests ACPI soft
off (S5). Discovery copies everything it needs before the page-table switch:
the PM1a and optional PM1b control and status registers, `SMI_CMD` with
`ACPI_ENABLE` and `ACPI_DISABLE`, and the S5 sleep types. A nonzero 64-bit
register block from FADT revision 3 or later wins over the 32-bit one, as
in ACPICA. The PM1 blocks must fit in system I/O space, support word
access at the base and have disjoint ranges. Validate the complete
event blocks including their enable halves before clearing any status.
Hardware-reduced ACPI, which uses the sleep control register instead,
is unsupported. As with the reset register, unsupported data never fails
discovery. The shell names the reason and stays usable.

The sleep types come from the `\_S5` package in the DSDT. The DSDT must
pass its signature, length and checksum checks. RealOS has no AML
interpreter. [The reader](../src/aml.rs) parses the table's structure
without running any of it. It accepts only a literal `Name (\_S5, Package)`
defined unconditionally. The element count must match, every element must
be an integer constant and the first two must fit in three bits. A
conditional, conflicting or method definition, an unknown term or a
malformed length disables shutdown. The message names the DSDT offset of
the term that decided, to compare with a disassembly. This can exclude
otherwise valid firmware. It leaves shell and reboot available.

To reach the package, the reader must find where every earlier root term
ends. Most terms carry their length, but some operands do not. The
Latitude tables size an `OperationRegion` with names, as in
`OperationRegion (SANV, SystemMemory, SANB, SANL)`, or with a call, as in
`\_SB.PC00.GMHB () + 0x5000`. A call is encoded as a name followed by its
arguments, so the reader must know which names are methods. It follows
ACPICA's table load (`AcpiPsGetNextNamepath` in [psargs.c](https://github.com/acpica/acpica/blob/version-20240827/source/components/parser/psargs.c)).
A single name searches the enclosing scopes as ACPI 6.6 section 5.3
describes. A method defined earlier in the table, or declared `External`,
is a call with its argument count. Any other name is a reference. A method
with arguments in a target position is refused, although ACPICA would call
it.

To find a definition, the reader walks the table again up to the
reference. It enters only scopes whose bytes contain the name and skips
method bodies, which define nothing while the table loads. A definition
inside `If`, `Else` or `While` makes the name ambiguous and disables
shutdown. Operands measured once are reused, so later lookups pass them
without repeating the work. Discovery runs before the heap and before the
page-table switch unmaps the tables, so the reader allocates nothing. A
work budget and a nesting limit bound its time and its use of the 512 KiB
kernel stack.

The sequence follows ACPI 6.6 sections 16.3.1 and 16.1.7 and the register
writes of ACPICA's legacy sleep. If `SCI_EN` is clear, require a reversible
mode switch, write `ACPI_ENABLE` and poll `SCI_EN` for up to three seconds.
An unresponsive control port or lack of ownership prevents the sleep
writes. Read split PM1a and PM1b control blocks as one value, their OR,
including during mode detection, polling and restoration. See the
[ACPI hardware specification](https://uefi.org/specs/ACPI/6.6/04_ACPI_Hardware_Specification.html)
section 4.8.1 and [ACPICA's register access](https://github.com/torvalds/linux/blob/v6.18/drivers/acpi/acpica/hwregs.c).
Preserve unrelated bits in both writes and clear the write-only
`GBL_RLS` and `SLP_EN` bits. Clear the fixed PM1 status bits, write
`SLP_TYP` and then `SLP_TYP` with `SLP_EN`. If the machine is still
running a second later, restore legacy mode when RealOS changed it and
report the failure with the RAM files intact.

RealOS cannot run `_PTS` or other AML, and it leaves general-purpose
events alone. The SCI is never routed. A stray interrupt on an unmasked
vector is still a fatal report. QEMU ignores these differences. Physical
firmware may behave differently. On b0023 the owner reported that the Dell
appeared to power off, so its firmware accepts this sequence without `_PTS`.

**Fixed after b0022.** The Dell reported `No ACPI power-off: \_S5 element
is not a constant.` before asking for confirmation. The earlier reader
accepted only constant region operands and blamed `\_S5` for any other
operand. Four public DSDTs failed the same way: three from the Latitude
5420, the 14-inch model of the 5520's generation, and one from the 5521
([linuxhw/ACPI at d6d30c6](https://github.com/linuxhw/ACPI/tree/d6d30c6ef6f45506567f25a302c64f009d8f5f4e/Notebook/Dell/Latitude)).
All four use the named and called operands above before `\_S5`. The new
reader gives sleep type 7 for each, in about 0.35 ms on the development
host. The 5520's own table has not been replayed, but b0023 powered the
Dell off.

QEMU covers q35 (ICH9, 64-bit register blocks) and i440fx (PIIX4, a
revision 1 FADT with 32-bit blocks). OVMF hands off in ACPI mode. The
smoke test also writes `ACPI_DISABLE` through the QEMU monitor first,
which exercises the switch back to ACPI mode. Each power-off must end
QEMU with exactly one `SHUTDOWN` event that the guest requested.

## Date and time

`date` reads the PC's battery-backed CMOS clock (MC146818-compatible) on
demand. It is independent of `uptime`, which measures elapsed time since
the processor check. There is no time zone and no clock setting. Other systems on
the same PC may keep the clock in local time (Windows) or UTC (Linux).
RealOS prints what the clock holds and says so.

The kernel reads the time and date fields, status registers B and D and
an optional century register. It waits while status register A reports
an update in progress, then requires two complete reads to agree. Reject
a clock with updates disabled even if the readings agree. Remember a
cleared validity bit for the rest of the boot because reading register D
can itself set the bit. An absent chip reads 0xFF, never finishes an
update and reports that the clock is not responding.
Index writes keep bit 7 clear, which leaves NMIs enabled as Linux does.
The index port is often write-only, so its old value cannot be restored.
Only the foreground reads the clock.

The FADT supplies the century register index, which must lie outside the
clock registers in bank 0. The IA-PC flag for an absent CMOS clock disables
`date`. `src/rtc.rs` handles BCD and binary, 12- and 24-hour modes and month
lengths, including leap years. Every field is range-checked, so invalid data
fails with a message instead of printing an impossible date. Without a
century register, years 70–99 mean 1970–1999 and 00–69 mean 2000–2069.
The weekday is computed from the date because register 6 is unreliable.

QEMU starts the clock at a fixed instant before a leap-day midnight. The
smoke test bounds each reading by the host's elapsed time and compares the
clock's progress with `uptime`. It then freezes and resumes the guest
clock to test error handling. OVMF resets out-of-range years at boot, so
century rollover and unusual encodings are host tests only.

## Kernel heap

Rust's global allocator runs over one fixed window of virtual memory at
`0xffff_ffff_0000_0000`, 2 GiB below the kernel image. After the switch to
RealOS's page tables, the kernel backs the window with a quarter of the free
frames, rounded down to whole MiB and capped at 64 MiB. Unmapped pages on
both sides turn an overrun into a page fault. The window never grows or
shrinks, so allocation never edits page tables or takes frames from the
pool. The cost is RAM reserved whether or not it is used: 48 MiB of the
smoke test's 256 MiB guest, and 64 MiB on larger machines. Growing on
demand would require the allocator to share the frame pool and page tables
with `Memory` from inside any allocation. Revisit that when a subsystem
needs more than the cap.

[src/heap.rs](../src/heap.rs) keeps one bit per 16-byte granule, set while
allocated, in the first pages of the window. It is the frame allocator's
design at a finer grain. Allocation is first fit from the lowest word with
a free bit, skipping whole allocated runs, and honors alignments up to
4 KiB. Rust passes each block's size back on release, so blocks carry no
headers and adjacent free blocks merge without extra work. `realloc` grows
or shrinks in place when the neighboring granules allow. Release refuses a
block that is not fully allocated, and the kernel turns that into a panic.
The bitmap of a 64 MiB window takes 512 KiB.

The bookkeeping is safe Rust that never touches the memory it describes,
so host tests cover alignment, exhaustion, reuse, in-place resizing and
20,000 random operations against a model. The only unsafe code is the
[GlobalAlloc adapter](../kernel/heap.rs). A [lock](#locks) guards the
arena. Interrupt handlers do bounded work and must never allocate, so the
lock leaves interrupts enabled. A handler that tried would find the lock
held by the code it interrupted. The lock sees its own CPU as the holder
and panics instead of spinning forever. The crash reporter never
allocates, so it still works when the heap is full or corrupt. An
infallible allocation that fails ends in that report. Code that can run
out of memory in normal use, such as the editor, must use fallible
reservation instead.

The window is mapped with 4 KiB pages because pool frames are rarely
contiguous. Every new entry replaces a not-present one, which the CPU never
caches, so no TLB flush is needed (Intel SDM vol. 3, section 4.10.4.3).
`protect` checks both guards. The crash tests write one byte past the
window and request an allocation larger than the heap.

## Editing and storage

The shell owns one [RAM file store](../src/files.rs) for the boot. Saved
files and the open document are heap buffers of up to 1 MiB. The
[editor](../kernel/notepad.rs) works on an independent draft.
Saving replaces the stored copy. Discarding a draft leaves the last save
intact.

Every allocation in this path is fallible. Typing doubles a document's
buffer up to the limit and falls back to growing by one byte, so a nearly
full heap still accepts text until it is exhausted. A refused key leaves the
draft unchanged and says so. Saving prefers an exact-size copy. RAM-only
saves can reuse the old buffer when memory is short. Disk saves need
the old buffer for rollback. A failed first save lists nothing. Opening a file
that cannot be copied leaves the shell where it was. Host tests rehearse
each case with a test allocator that refuses large requests on one thread.
The [data disk](#data-disk) keeps these save and cancel semantics. The
editor title, `ls` and the restart and shutdown confirmations show the
storage type, so a RAM save cannot be mistaken for a durable one.

The editor's title shows one state: `New` until a file's first save, then
`Unsaved` after any edit, or `RAM` or `Disk` once saved. The footer gives a
message, an optional reason and key hints in `Key  Action` form. A failed
disk write keeps the draft open and unsaved and names the driver's or the
format's reason, such as `disk full`. When the editor closes after a discard,
or without ever saving a new file, the shell prints one dim line about the
file. A normal close prints nothing, because the footer already reported
the save.

The document tracks the cursor row and the byte offset of its line.
Crossing a newline updates both. Painting starts a screenful or less
above that line, so a keystroke near the end of a long note no longer
scans every preceding row. Inserting in the middle can still move up to
1 MiB. The editor widens the line numbers as needed and keeps the save
state visible when a path is wider than the screen. `cat` mirrors the
whole file to serial and skips drawing lines that will scroll offscreen.

### Directories and paths

[src/path.rs](../src/path.rs) only parses text. It splits a path into
steps (a name, `.` or `..`), notes whether it starts at the root or ends
with a slash, and checks every name before anything is looked up. The store
resolves the steps against its own tree. With no links, `..` always means
the parent and the root is its own parent, so resolving step by step is
exact.

The tree is one table of nodes. Each node holds its name, its parent's
index and either a directory marker or the file's text. The root has no
node. Removing an entry marks its slot free for reuse, so the indices of
live entries never change. Only empty directories can be removed, so every
live node's parent is the root or a live directory. The table has no
pointers between nodes, which keeps the snapshot format simple.
Lookups scan the whole table. The cap of 1,024 entries bounds that work,
and 16 levels of nesting bound the walk that prints a path.

The store also owns the current directory. `rm` refuses that directory,
and each of its ancestors contains it, so the index stays valid without the
shell's help. New entries are checked before anything changes: the parent
exists and is a directory, the name is free, the caps allow it and the node
table can grow. A failed `mkdir` or save leaves the tree as it was. Opening
a new file creates nothing until it is saved, so canceling an edit leaves
no trace. Listings put directories first and sort by name. They allocate
their result fallibly and report when memory is short.

The prompt shows the current directory's name, which is at most 24
characters, and `pwd` prints the full path. The longest absolute file path
has 16 directories, a filename and 17 slashes, or 425 bytes. The shell
leaves room for that path and the longest path command. It cancels any
line that overflowed and excludes it from history. Silently accepting a
prefix could let `rm` delete a different entry. Error messages are fixed
strings, so they never need memory.

## Data disk

The v0.2.0 implementation keeps files on a disposable virtual disk in QEMU.
The owner can format a disk, save notes, power off and read them in a
new QEMU process.

### Choices

- **NVMe.** The Dell's SSD is an NVMe 1.4 drive. QEMU emulates NVMe, so
  the driver can grow into the one [installation](ROADMAP.md#v080-installation-and-recovery)
  needs. The [block interface](ARCHITECTURE.md#storage-and-files) should
  also accommodate other devices.
- **Only QEMU's controller.** This driver accepts PCI ID `1b36:0010` alone.
  After Identify Controller, only a drive with the launcher's
  `realos-data` serial may be written. Every other drive is
  [read-only](#read-only-drives). The launcher
  checks for a separate regular image and creates it exclusively if missing.
  `disk` lists any other NVMe controller, including the Dell's, and the
  driver never maps or resets it. [Physical storage](ROADMAP.md#v070-storage)
  will bring up the Dell's controller in read-only mode.
- **Legacy PCI configuration ports.** Mechanism #1 (`0xCF8` and `0xCFC`)
  reaches the first 256 bytes of every function on q35, i440fx and the
  Dell, and it needs no mapping. That covers the header and BARs. Use ACPI
  MCFG for the planned PCI Express configuration path. The scan
  visits every device on every bus, and functions 1-7 only behind
  multi-function devices: 8,192 reads at most.
- **Polling.** One command at a time, from the foreground, with legacy
  interrupts masked in the command register and MSI left off. No new
  interrupt route is needed and interrupt handlers stay unchanged. This is
  a stopgap until the [asynchronous block layer](ROADMAP.md#v070-storage).
- **The whole tree on the disk.** A single snapshot gives the current
  editor a simple rollback path. The editor title, `ls` and confirmations
  identify where a save went. Keep the snapshot implementation for tests
  as the [VFS](ARCHITECTURE.md#storage-and-files) gains other backends.

### Driver

[kernel/disk.rs](../kernel/disk.rs) maps two register pages uncached in
the device window above the APIC pages, with an unmapped page after them.
The BAR must be firmware-assigned, page-aligned, within the CPU's physical
address width and outside every memory map entry other than reserved ones.
OVMF places QEMU's at 512 GiB. Doorbells for queues 0 and 1 must fit the
two pages.

Each controller takes 21 frames from the pool for the boot: four queue pages, a 64 KiB
bounce buffer and one PRP list page that permanently lists bounce pages
1-15. Data is copied through the bounce buffer, so heap buffers never need
physical addresses. The driver requires the NVM command set, 4 KiB memory
pages, a namespace without metadata and sectors of 512 to 4,096 bytes.
Transfers respect MDTS.

Each command is written to its queue entry, fenced, then announced with
the doorbell. The driver polls the completion's phase bit for up to five
seconds. A timeout or a mismatched command identifier stops the driver
until a controller reset. Even preparing a write is forbidden while an
earlier command could still be using the bounce buffer. An error status
fails only that request. Every save ends with a Flush command to account
for volatile write caches. Before a restart or power-off, the driver requests a normal NVMe
shutdown and waits up to five seconds. If the restart or power-off fails,
it resets the controller and the shell carries on.

### Format

[src/store.rs](../src/store.rs) is RealOS's own format with 4 KiB blocks.
Blocks 0 and 1 are the headers of two equal slots that follow them. A
header holds a magic value, version, slot number, sequence number, snapshot
length, slot size and two CRC-32C checksums, one for the snapshot and one
for the header itself. A save writes the whole tree into the slot that the
newest header does not use and flushes. Only then does it write that
slot's header with the next sequence number, and it flushes again. Loading
takes the newest header whose two checksums match. A power cut or a failed
write at any point therefore leaves the previous save complete.

A slot holds at most 128 MiB, twice the largest heap, so a volume ends at
256 MiB and 8 KiB however large the disk is. Probing reads only the two
header blocks and the snapshots they describe. Two zero header blocks mean
`Unformatted`. Formatting requires confirmation and checks the entire
disk for zeros, including an odd trailing block. Disks over 256 MiB plus
8 KiB cannot be formatted, keeping this foreground scan bounded. Disks
under 1 MiB are `TooSmall`. Foreign data or an unsupported checksummed
version in either header blocks a writable mount even if the other header
is valid. Conflicting slot sizes or no complete RealOS snapshot mean
`Damaged`. Loading checks the CRC again on the bytes decoded into files.
An exhausted sequence number stops a save before any write.

The snapshot is the node table as it stands, free slots included, so
parent indices need no translation. `restore()` checks every invariant the
store relies on: names, parents, depth, unique names, sizes and printable
text. Damaged data that passes its checksum still cannot break the store
or the editor's ASCII assumption.

### Write-through

[kernel/storage.rs](../kernel/storage.rs) writes the whole tree as the
next snapshot and reports success only after the final flush. The editor
stages one file at a time. If writing fails, the previous RAM copy is
restored or the new entry removed, and the draft stays open for retry.
Later saves exclude discarded drafts. A final flush error
leaves the disk outcome uncertain because the new header may already
have reached the device. Failed writes after `mkdir` or `rm` keep the
change in RAM. `ls`, `disk` and the power confirmations warn until a
later write succeeds.

### Verification

Host tests cut power after every write and every flush of a save, then
keep several subsets of the cached writes. Each case loads exactly the old
or the new tree. Other host tests cover damaged headers and data,
foreign, tiny and full disks, exhausted memory, malformed snapshots, PCI
scanning and BAR decoding, NVMe structures and queue phases.

`make smoke` runs the cold-boot test in separate QEMU processes using
a temporary image under `target/`. It checks that discarded edits stay
out of later saves. QEMU's `blkdebug` driver fails every write, or only
the header writes after the new snapshot is on the disk. The test damages
the newest snapshot, then both. It also boots disks holding random data,
data past the headers, and too few blocks. The host compares image hashes
wherever RealOS must not write. Probes also passed with 4 KiB sectors and
on the i440fx machine.

Real hardware and transfers with an MDTS below 64 KiB still need testing.
QEMU checks that a controller with the wrong serial is read-only. Host
tests cover PCI scanning and filtering for other vendors.

## Read-only drives

RealOS reads the partition table of a QEMU drive without writing to it.
The [storage milestone](ROADMAP.md#v070-storage) will read the Dell's
SSD through the interrupt-driven driver.

### Choices

- **The serial decides.** RealOS starts up to five of QEMU's NVMe
  controllers at boot. The first whose Identify Controller data carries
  the launcher's `realos-data` serial becomes the data disk. Every other
  drive starts read-only, including a second `realos-data`. The caller of
  `Controller::start` grants or withholds write permission, and `reset()`
  allows writes only when that permission and the serial agree. Each reset
  withdraws the permission first.
- **Enforced at submission.** `run()` passes every command through
  `nvme::permitted` before it enters a queue. A read-only drive may be
  identified, receive its I/O queue pair and be read. Write, Flush and any
  other opcode return an error without reaching the controller. The
  partition reader sees a drive only through `gpt::Sectors`, which has no
  write method. The launcher's `REALOS_DRIVE` also has QEMU refuse writes.
- **Sectors, not blocks.** GPT counts in the drive's logical blocks, so
  the driver now reads whole sectors of 512 to 4,096 bytes. RealOS's own
  format still uses 4 KiB blocks on the same path. A drive whose size is
  not a whole number of blocks can be read but cannot be the data disk.
- **Read on request.** The boot only identifies the drives and prints a
  line only for one that failed to start. `disk` reads the tables each
  time it runs.
- **No repair.** UEFI 2.11 §5.3.2 says software must restore a damaged
  copy from the good one. RealOS reports the damage and lists the good
  copy. Writing partition tables waits for the [installer](ROADMAP.md#v080-installation-and-recovery).

### Partition table reader

[src/gpt.rs](../src/gpt.rs) follows UEFI 2.11 chapter 5 and allocates
nothing. LBA 0 needs the 0xAA55 signature and a record of type 0xEE. Like
Linux, RealOS accepts a hybrid MBR whose other records describe
partitions. A header needs the `EFI PART` signature, revision 1.0, a size
from 92 bytes to one sector, a matching CRC-32 and its own LBA. Its usable
range must lie on the drive, clear of LBA 0 and the header. Entries must
be 128 × 2ⁿ bytes and at most 4 KiB, in an array of at most 1 MiB that lies
between its header and the usable range as §5.3.1 requires. The array's
CRC must match. Used entries have a nonzero type GUID and lie inside the
usable range without overlapping. The reader lists up to 128 and refuses a
table with more. A wrong checksum is reported before a bad entry. Like
Linux, it ignores reserved fields.

The array is streamed through a 4 KiB stack buffer. The 16 KiB result
holds the listed entries. The primary at LBA 1 is used when valid. Its
AlternateLBA must name a backup after the usable range that agrees with it
on the usable range, disk GUID, entry count and size and array CRC, and
that points back to LBA 1. A disagreement is reported but does not hide the
table. If the primary fails, the backup at the last LBA is used. If both
fail, `disk` shows the primary's reason. The specification calls the
checksum only a "32-bit CRC". GPT tools use the IEEE 802.3 CRC-32.

### Firmware writes

OVMF restores a damaged primary table during boot, before RealOS runs,
as §5.3.2 directs. With Fedora's edk2-ovmf 20261117-3.fc45 on QEMU 11.1.4,
a header with one changed byte came back to its original contents. Firmware
that follows the specification may do the same to the Dell's SSD. RealOS's
read-only promise covers only RealOS. The smoke test therefore attaches its
damaged drive read-only.

The same firmware booted the USB image from an attached drive in
preference to the boot image. [scripts/qemu](../scripts/qemu) now gives
the boot image an explicit boot index.

### Decisions for the Dell's SSD

These choices describe the polled QEMU driver. The [storage milestone](ROADMAP.md#v070-storage)
revisits the first two when NVMe moves to MSI-X and ECAM.

- **No MSI-X.** The driver polls with interrupts masked.
- **No ACPI MCFG.** The legacy configuration ports reach the header and
  BARs, which are all the driver reads.
- **No Host Memory Buffer.** A drive uses host memory only after the host
  enables it with Set Features (feature 0Dh), which `nvme::permitted`
  refuses. Show the requested size when the physical driver arrives.
  Revisit allocation if a real workload warrants the memory cost.
- **Timeouts before timer interrupts.** The [monotonic clock](#clock)
  provides elapsed time before the first interrupt. A future read-only
  probe must still skip the device if calibration fails. The USB report
  must remain available.

### Verification

Host tests cover valid tables at 512 and 4,096 bytes per sector, unused
slots, names and GUIDs, and every header rule. One test flips each byte
of either copy's header and array and checks that the table survives from
the other copy. Another sets every byte of both headers and arrays to four
values, with and without a valid header checksum, and truncates the drive
at every length. Read errors, bad entries, too many partitions and drives
without a GPT are also tested. The test drive fails any read past its end.
Eight deliberate bugs in the reader each failed a test. The ignored
`gpt::tests::replay` test listed sfdisk tables at both sector sizes and
the b0026 USB image exactly as sfdisk did. Another test checks the NVMe
allowlist for every opcode.

`make smoke` boots four read-only drives in front of a data disk. They
hold sfdisk tables at 512 and 4,096 bytes per sector, a damaged primary and
no table. The test formats the data disk and writes to it, checks every
line of `disk` and confirms each drive image is byte-for-byte unchanged.
QEMU allows writes to two of them, so only RealOS's driver protects them.

Untested: other vendors' controllers, real hardware, MDTS below 64 KiB,
hybrid MBRs in QEMU, and tables with more than 128 partitions in QEMU.

## Project stewardship

Keep the name RealOS. Agents may revise these choices with evidence and a
short explanation of the tradeoff. Use reviewed crates, C, assembly and
firmware where useful. Study existing drivers and preserve provenance when
reusing code. The public [repository](https://github.com/esotericode/realoperatingsystem)
begins with the reviewed source and documentation. The project has no
license of its own yet. Until it has one, copy only permissively licensed
code, as the [architecture](ARCHITECTURE.md#licensing) explains. Preserve
third-party notices and keep machine-specific identifiers local.
