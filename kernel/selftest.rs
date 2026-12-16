//! Interactive checks on the running kernel. No storage handle, firmware
//! changes, intentional faults or reboot. See docs/DESIGN.md#hardware-self-test.
use crate::{
    apic, boot, clock,
    console::{Console, Ink},
    cpus, flight, hardware,
    memory::Memory,
    platform::Discovery,
    processor, threads,
};
use core::{
    fmt::{self, Write},
    sync::atomic::Ordering::Relaxed,
    time::Duration,
};
use realos::{
    Key, Keyboard,
    clock::wait_until,
    selftest::{self, Status, Totals},
};

struct Report<'a> {
    screen: &'a mut Console,
    totals: Totals,
}

impl Report<'_> {
    fn row(&mut self, label: &str, status: Status, detail: fmt::Arguments<'_>) {
        self.totals.record(status);
        let (ink, tag) = match status {
            Status::Pass => (Ink::Prompt, "PASS"),
            Status::Fail => (Ink::Error, "FAIL"),
            Status::Skip => (Ink::Command, "SKIP"),
        };
        self.screen.text(ink, tag);
        self.screen
            .styled(Ink::Heading, format_args!("  {label:<10}"));
        let _ = writeln!(self.screen, "{detail}");
        self.screen.flush();
    }

    fn summary(&mut self) {
        let t = &self.totals;
        let ink = if t.failed != 0 {
            Ink::Error
        } else if t.skipped != 0 {
            Ink::Command
        } else {
            Ink::Prompt
        };
        self.screen.styled(
            ink,
            format_args!(
                "\n{} passed    {} failed    {} skipped\n",
                t.passed, t.failed, t.skipped
            ),
        );
        self.screen.flush();
    }
}

// Observe three separate timer interrupts while the boot CPU can still
// check the timeout independently. Halting here would make a failed timer
// look like a frozen machine. Use the same interval as flight. Elapsed
// times are observations, never a responsiveness threshold.
fn timer(local: bool) -> Result<(u128, u128), &'static str> {
    let ticks = || {
        if local {
            cpus::this().timer.load(Relaxed)
        } else {
            hardware::timer_interrupts().1
        }
    };
    let mut low = u128::MAX;
    let mut high = 0;
    for _ in 0..3 {
        let before = ticks();
        let start = clock::now();
        if local {
            // Through the scheduler, which owns this CPU's timer.
            threads::arm(start + flight::FRAME);
        }
        let fired = wait_until(clock::now, start + Duration::from_secs(1), || {
            ticks() != before
        });
        let elapsed = clock::now().saturating_since(start).as_micros();
        if local {
            threads::disarm();
        }
        if !fired? {
            return Err("No interrupt within one second");
        }
        low = low.min(elapsed);
        high = high.max(elapsed);
    }
    Ok((low, high))
}

fn automatic(r: &mut Report<'_>, memory: &mut Memory, machine: &Discovery, local: bool) {
    let enabled = machine.as_ref().ok().map(|p| p.processors);
    let started = boot::processors().map(|mp| mp.cpus().len());
    let n = cpus::online();
    let idle = cpus::all()
        .iter()
        .filter(|cpu| cpu.online() && cpu.idle())
        .count();
    let legacy = boot::option("irq=pic");
    let coverage = selftest::processors(enabled, started, n, idle, legacy, local);
    r.row(
        "CPUs",
        coverage,
        format_args!(
            "{} enabled, {} started, {n} online, {idle} idle",
            enabled.unwrap_or(0),
            started.unwrap_or(0)
        ),
    );
    if let Some(cpu) = cpus::all().iter().find(|cpu| !cpu.online()) {
        r.screen.styled(
            Ink::Error,
            format_args!("      CPU {}     {}\n", cpu.number(), cpus::state_name(cpu)),
        );
    }
    r.screen.progress("Checking timer delivery...");
    match timer(local) {
        Ok((lo, hi)) if local => r.row(
            "Timer",
            Status::Pass,
            format_args!(
                "3 x {} ms armed, observed {lo}-{hi} us",
                flight::FRAME.as_millis()
            ),
        ),
        Ok((lo, hi)) => r.row(
            "Timer",
            Status::Pass,
            format_args!("3 PIT ticks, waits {lo}-{hi} us"),
        ),
        Err(e) => r.row("Timer", Status::Fail, format_args!("{e}")),
    }
    r.screen.progress("Checking kernel memory...");
    match memory.audit() {
        Ok(pages) => r.row(
            "Guards",
            Status::Pass,
            format_args!("{pages} table frames, WP + NX, stack and heap guards"),
        ),
        Err(e) => r.row("Guards", Status::Fail, format_args!("{e}")),
    }
    match memory.probe(256) {
        Ok(()) => r.row(
            "RAM",
            Status::Pass,
            format_args!("1 MiB scratch verified and released"),
        ),
        Err(e) => r.row("RAM", Status::Fail, format_args!("{e}")),
    }
    if n == 1 {
        r.row(
            "Sharing",
            Status::Skip,
            format_args!("Needs at least two online CPUs"),
        );
        return;
    }
    r.screen
        .progress("Checking shared memory, clocks and CPU wakeups...");
    if let Err(e) = cpus::sharing(|name, ok, detail| r.row(name, Status::checked(ok), detail)) {
        r.row("Sharing", Status::Fail, format_args!("{e}"));
    }
}

fn rtc(machine: &Discovery) -> Result<realos::rtc::DateTime, &'static str> {
    let clock = machine.as_ref().map(|p| p.clock).unwrap_or_default();
    if !clock.present {
        return Err("No firmware clock");
    }
    hardware::read_clock(clock.century).and_then(realos::rtc::decode)
}

/// The only manual observation. While waiting for Space the normal shell
/// path executes STI/HLT with no deadline. A countdown would arm the very
/// timer we want to check is quiet. Esc leaves the test at either stage.
fn idle(r: &mut Report<'_>, kb: &mut Keyboard, machine: &Discovery, local: bool, drops: u64) {
    r.screen
        .progress("Wait about 5 seconds, then press Space to test idle wake.");
    loop {
        let outer_start = clock::now();
        let first = rtc(machine);
        let (a, p) = hardware::timer_interrupts();
        let start = clock::now();
        let (key, halted) = hardware::idle_key(kb);
        let elapsed = clock::now().saturating_since(start);
        let (b, q) = hardware::timer_interrupts();
        match key {
            Key::Cancel => return,
            Key::Text(b' ') if halted => {
                let last = rtc(machine);
                let outer = clock::now().saturating_since(outer_start);
                let apic = b.wrapping_sub(a);
                let pit = q.wrapping_sub(p);
                let lost = hardware::DROPPED.load(Relaxed).wrapping_sub(drops);
                r.row(
                    "Idle",
                    selftest::idle(halted, apic, pit, local),
                    format_args!(
                        "{} ms, {apic} APIC and {pit} PIT timer IRQs",
                        elapsed.as_millis()
                    ),
                );
                match (first, last) {
                    (Ok(a), Ok(b)) => match selftest::calendar_delta(a, b) {
                        Some(s) => r.row(
                            "RTC",
                            selftest::compare_clocks(elapsed, outer, s),
                            format_args!("Firmware clock advanced {s} s during idle"),
                        ),
                        None => r.row(
                            "RTC",
                            Status::Fail,
                            format_args!("Firmware clock moved backwards"),
                        ),
                    },
                    (Err(e), _) | (_, Err(e)) => r.row("RTC", Status::Skip, format_args!("{e}")),
                }
                r.row(
                    "Keyboard",
                    Status::checked(lost == 0),
                    format_args!("Space received, {lost} dropped scan codes"),
                );
                r.summary();
                while hardware::key(kb) != Key::Cancel {}
                return;
            }
            Key::Text(b' ') => r
                .screen
                .progress("Space arrived early. Wait 5 seconds, then press Space."),
            _ => {}
        }
    }
}

pub fn run(
    c: &mut Console,
    kb: &mut Keyboard,
    memory: &mut Memory,
    machine: &Discovery,
    time: &clock::Calibration,
) {
    let sky = c.sky();
    c.set_sky(None);
    c.clear();
    c.background("Esc  return to shell");
    c.text(Ink::Prompt, "RealOS");
    c.styled(
        Ink::Heading,
        format_args!(
            "  /  Hardware test    v{}    {:016x}\n",
            env!("REALOS_VERSION"),
            boot::build_id()
        ),
    );
    let cpu = processor::identify();
    let _ = writeln!(c, "{}", cpu.brand().unwrap_or(cpu.vendor_id()));
    let _ = writeln!(
        c,
        "{}    /    {} MiB usable",
        time.summary(),
        boot::usable_bytes() >> 20
    );
    let wake = apic::wake();
    let mode = wake.map_or("periodic PIT", |w| w.mode());
    let _ = writeln!(c, "{}    /    {mode}\n", apic::name());
    c.flush();

    let drops = hardware::DROPPED.load(Relaxed);
    let mut r = Report {
        screen: c,
        totals: Totals::default(),
    };
    automatic(&mut r, memory, machine, wake.is_some());
    idle(&mut r, kb, machine, wake.is_some(), drops);
    c.clear();
    c.set_sky(sky);
    c.backdrop();
    c.text(Ink::Dim, "Hardware test closed.\n");
}
