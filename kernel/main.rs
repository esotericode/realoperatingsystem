#![no_std]
#![no_main]

extern crate alloc;

mod apic;
mod boot;
mod clock;
mod console;
mod cpus;
mod crash;
mod descriptors;
mod diagnostics;
mod disk;
mod flight;
mod hardware;
mod heap;
mod memory;
mod notepad;
mod platform;
mod power;
mod processor;
mod scene;
mod selftest;
mod storage;
mod sync;
mod threads;
mod video;

use console::{Console, Ink};
use core::fmt::Write;
use hardware::Serial;
use realos::{
    Editor, Key, Keyboard,
    power::{Refusal, Restart},
};
use scene::Sky;
use storage::{Kept, Storage};

#[unsafe(no_mangle)]
pub extern "C" fn kmain() -> ! {
    hardware::init_serial();
    let _ = writeln!(Serial, "RealOS {}", env!("REALOS_VERSION"));
    // SAFETY: single boot processor, IF clear, once before any interrupt source.
    unsafe { descriptors::install() };
    boot::enter(boot::Stage::Display);
    // SAFETY: the foreground exclusively owns the mapping. A fatal error
    // may permanently take over the display, but can never resume this code.
    let video = unsafe { video::Video::new(boot::framebuffer()) };
    boot::enter(boot::Stage::Processor);
    let cpu = processor::identify();
    processor::check(&cpu);
    clock::start();
    boot::enter(boot::Stage::Memory);
    // SAFETY: one boot CPU, one allocator, no earlier allocations.
    let mut memory = unsafe { memory::Memory::initialize() };
    boot::enter(boot::Stage::Platform);
    let machine = platform::discover();
    platform::describe(&mut Serial, &machine);
    let memory_mib = boot::usable_bytes() >> 20;
    let _ = writeln!(
        Serial,
        "display {}x{} usable {} MiB",
        video.w, video.h, memory_mib
    );
    boot::enter(boot::Stage::Paging);
    // SAFETY: single CPU, interrupts disabled, descriptor tables installed.
    unsafe { memory.activate() }.expect("cannot install kernel page tables");
    boot::enter(boot::Stage::Heap);
    let (start, len) = memory.map_heap().expect("cannot map the kernel heap");
    // SAFETY: map_heap reserved this window for the heap alone, for the
    // whole boot. Nothing has allocated yet.
    unsafe { heap::install(start, len) }.expect("cannot start the kernel heap");
    // The standalone keyboard diagnostic does not even probe the timers.
    if boot::option("keyboard-check") {
        let mut screen = Console::new(video, memory_mib);
        diagnostics::keyboard_check(&mut screen, &machine);
    }
    // The hardware report and the PIC diagnostic path leave the other
    // CPUs parked by Limine. Elsewhere they halt in RealOS until started.
    if !boot::option("probe") && !boot::option("irq=pic") {
        cpus::release(&mut memory);
    }
    boot::enter(boot::Stage::Clock);
    let time = clock::calibrate(&cpu, &machine, &mut memory);
    if time.choice.is_none() && !boot::option("probe") {
        panic!("No usable TSC calibration. Try the USB hardware check.");
    }
    boot::enter(boot::Stage::Console);
    #[cfg(feature = "fault-tests")]
    crash::test_early_panic();
    let mut screen = Console::new(video, memory_mib);
    if boot::option("probe") {
        platform::report(&mut screen, &machine, &memory, &cpu, &time);
    }
    screen.backdrop();
    screen.welcome();
    let mut keyboard = Keyboard::default();
    let mut editor = Editor::default();
    hardware::init(&machine, &mut memory);
    cpus::bring_up();
    threads::start(&mut memory);
    boot::enter(boot::Stage::Storage);
    let mut storage = Storage::start(&mut memory);
    storage.banner(&mut screen);
    screen.edit(&editor, false);
    boot::enter(boot::Stage::Shell);
    #[cfg(feature = "fault-tests")]
    crash::exercise(&mut memory);
    let _ = writeln!(Serial, "ready");
    loop {
        match hardware::key(&mut keyboard) {
            Key::Enter => {
                screen.edit(&editor, true);
                if let Some(line) = editor.submit() {
                    command(
                        &mut screen,
                        &mut keyboard,
                        &mut storage,
                        &mut memory,
                        &machine,
                        &time,
                        line.text(),
                    );
                } else {
                    fail(&mut screen, "Line too long. Command canceled.");
                }
            }
            Key::Clear => screen.clear(),
            key => editor.edit(key),
        }
        screen.edit(&editor, false);
    }
}

fn command(
    c: &mut Console,
    kb: &mut Keyboard,
    storage: &mut Storage,
    memory: &mut memory::Memory,
    machine: &platform::Discovery,
    time: &clock::Calibration,
    line: &str,
) {
    let (cmd, args) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
    // Paths never contain spaces. Echo keeps its text as typed.
    let (args, text) = (args.trim(), args);
    match cmd {
        "" => {}
        "help" => {
            for (name, detail) in [
                ("edit PATH", "Open or create a text file"),
                ("ls", "List a directory. Use cat PATH or rm PATH"),
                ("mkdir DIR", "Make a directory. Use cd DIR and pwd"),
                ("disk", "Drives and partitions. format prepares a data disk"),
                ("about", "Overview. Try cpu, cpus, memory and display"),
                ("memmap", "Inspect ranges. Try stress to test RAM"),
                ("selftest", "Check processors, timers, memory and idle wake"),
                ("protect", "Check page permissions and stack guards"),
                ("threads", "List threads. Try spin N, nap N, park N, stop"),
                ("dmesg", "Boot log. Try acpi for interrupt routes"),
                ("keytest", "Inspect keyboard events. Esc returns."),
                ("date", "Date and time from the firmware clock"),
                ("uptime", "Time since the processor check"),
                ("echo", "Print a message"),
                ("sky", "Show or cycle the landscape. sky off hides it."),
                ("flight", "Steer through a star field. Esc returns."),
                ("reboot", "Restart after confirming"),
                ("shutdown", "Power off after confirming"),
                ("clear", "Clear the console"),
                ("help", "Show these commands"),
            ] {
                c.hint(name, detail);
            }
        }
        "uptime" => {
            let elapsed = clock::now().elapsed();
            let (total, millis) = (elapsed.as_secs(), elapsed.subsec_millis());
            let _ = writeln!(
                c,
                "Uptime: {}h {:02}m {:02}.{millis:03}s",
                total / 3600,
                total / 60 % 60,
                total % 60
            );
        }
        "date" => {
            let clock = machine.as_ref().map(|p| p.clock).unwrap_or_default();
            if !clock.present {
                c.text(Ink::Error, "No CMOS clock. The firmware reports none.\n");
                return;
            }
            match hardware::read_clock(clock.century).and_then(realos::rtc::decode) {
                Ok(now) => {
                    let _ = writeln!(c, "{now}");
                    c.text(Ink::Dim, "Firmware clock without a time zone.\n");
                }
                Err(e) => c.styled(Ink::Error, format_args!("Clock unavailable: {e}.\n")),
            }
        }
        "echo" => {
            let _ = writeln!(c, "{text}");
        }
        "edit" => {
            let name = if args.is_empty() { "notes.txt" } else { args };
            notepad::run(c, kb, storage, name);
        }
        "ls" => notepad::list(c, storage, if args.is_empty() { "." } else { args }),
        "cat" => match storage.files.read(args) {
            Ok(text) => c.print_file(text),
            Err(message) => fail(c, message),
        },
        "rm" => match storage.files.remove(args) {
            Ok(()) => changed(c, storage, "Removed from RAM.", "Removed from the disk."),
            Err(message) => fail(c, message),
        },
        "mkdir" => match storage.files.make_dir(args) {
            Ok(()) => changed(
                c,
                storage,
                "Directory created in RAM.",
                "Directory created on the disk.",
            ),
            Err(message) => fail(c, message),
        },
        "cd" => match storage
            .files
            .change_dir(if args.is_empty() { "/" } else { args })
        {
            Ok(()) => c.set_place(storage.files.here()),
            Err(message) => fail(c, message),
        },
        "pwd" => {
            let _ = writeln!(c, "{}", storage.files.location());
        }
        "disk" => storage.report(c),
        "format" => format(c, kb, storage, args),
        "about" => c.about(),
        "acpi" => {
            platform::describe(c, machine);
            c.text(Ink::Prompt, "Keyboard     Scanning acknowledged\n");
            let _ = writeln!(c, "Active IRQs  {}", apic::name());
            let _ = writeln!(c, "Wake timer   {}", hardware::WakeSource);
            let (local, pit) = hardware::timer_interrupts();
            let _ = writeln!(c, "Timer IRQs   {local} local APIC, {pit} PIT");
        }
        "selftest" => {
            if threads::workers() > 0 {
                c.text(
                    Ink::Error,
                    "Stop the background threads first. Try stop all.\n",
                );
            } else if args.is_empty() {
                selftest::run(c, kb, memory, machine, time);
            } else {
                c.text(Ink::Error, "Run selftest without arguments. Esc returns.\n");
            }
        }
        "cpu" => processor::report(c, time),
        "cpus" => match args {
            "" => cpus::report(c, machine),
            "test" => cpus::test(c),
            _ => c.text(Ink::Error, "Try cpus or cpus test.\n"),
        },
        "memory" => diagnostics::memory(c, memory),
        "threads" => threads::report(c),
        "spin" | "nap" | "park" => start(c, memory, cmd, args),
        "stop" => stop(c, args),
        "protect" => memory.protection(c),
        "stress" => memory.stress(c, args),
        "memmap" => diagnostics::memmap(c, args),
        "display" => diagnostics::display(c),
        "keytest" => diagnostics::keytest(c, kb),
        "dmesg" => {
            let _ = writeln!(
                c,
                "RealOS {} / {} / {:016x}",
                env!("REALOS_VERSION"),
                boot::firmware(),
                boot::build_id()
            );
            for (i, stage) in boot::stages().iter().enumerate() {
                let _ = writeln!(c, "[{i:02}] {stage}");
            }
        }
        "clear" => c.clear(),
        "reboot" => reboot(c, kb, storage, machine, args),
        "shutdown" => shutdown(c, kb, storage, machine, args),
        "sky" => {
            let sky = match args {
                "" => c.next_sky(),
                "off" => {
                    c.set_sky(None);
                    return;
                }
                "night" => Sky::Night,
                "dusk" => Sky::Dusk,
                "dawn" => Sky::Dawn,
                _ => {
                    c.text(
                        Ink::Error,
                        "Try sky dusk, sky night, sky dawn or sky off.\n",
                    );
                    return;
                }
            };
            c.set_sky(Some(sky));
            c.text(Ink::Accent, sky.name());
            c.text(Ink::Plain, "\n");
        }
        "flight" => {
            let _ = writeln!(Serial, "flight started");
            flight::fly(&mut c.video, kb);
            c.backdrop();
            let _ = writeln!(Serial, "flight landed");
        }
        _ => c.text(Ink::Error, "Unknown command. Try help.\n"),
    }
}

/// Start busy threads that the shell owns.
fn start(c: &mut Console, memory: &mut memory::Memory, name: &str, args: &str) {
    let (kind, body): (_, threads::Body) = match name {
        "nap" => (threads::Kind::Nap, threads::nap),
        "park" => (threads::Kind::Park, threads::park),
        _ => (threads::Kind::Spin, threads::spin),
    };
    let count = match args {
        "" => 1,
        n => match n.parse::<usize>() {
            Ok(n @ 1..=threads::MAX) => n,
            _ => {
                let _ = writeln!(
                    c,
                    "Try {name} or {name} N, with N from 1 to {}.",
                    threads::MAX
                );
                return;
            }
        },
    };
    let mut started = alloc::vec::Vec::new();
    let mut error = None;
    for _ in 0..count {
        let seed = clock::now().nanos();
        match threads::spawn(memory, kind, body, seed) {
            Ok(id) => started.push(id),
            Err(e) => {
                error = Some(e);
                break;
            }
        }
    }
    match started.as_slice() {
        [] => {}
        [id] => {
            let _ = writeln!(c, "Started {name} thread {id}. Stop it with stop {id}.");
        }
        [first, .., last] => {
            let _ = writeln!(
                c,
                "Started {name} threads {first} to {last}. Stop them with stop all."
            );
        }
    }
    if let Some(e) = error {
        fail(c, e);
    }
}

/// Stop threads the shell started, and wait until each has released its
/// stack and memory.
fn stop(c: &mut Console, args: &str) {
    let ids: alloc::vec::Vec<u64> = match args {
        "all" => threads::owned().collect(),
        id => match id.parse::<u64>() {
            Ok(id) => alloc::vec![id],
            Err(_) => {
                c.text(
                    Ink::Error,
                    "Try stop ID or stop all. threads lists the IDs.\n",
                );
                return;
            }
        },
    };
    if ids.is_empty() {
        c.text(Ink::Dim, "No threads to stop.\n");
        return;
    }
    let mut stopped = 0;
    for id in ids {
        match threads::stop(id) {
            Ok(()) => stopped += 1,
            Err(e) => {
                c.styled(Ink::Error, format_args!("Thread {id}: {e}\n"));
            }
        }
    }
    match stopped {
        0 => {}
        1 => c.text(Ink::Dim, "Stopped 1 thread.\n"),
        n => c.styled(Ink::Dim, format_args!("Stopped {n} threads.\n")),
    }
}

fn fail(c: &mut Console, message: &str) {
    c.styled(Ink::Error, format_args!("{message}\n"));
}

/// Report a change already made in RAM after writing it through.
fn changed(c: &mut Console, storage: &mut Storage, ram: &str, disk: &str) {
    match storage.commit(None) {
        Ok(Kept::Ram) => c.styled(Ink::Dim, format_args!("{ram}\n")),
        Ok(Kept::Disk) => c.styled(Ink::Dim, format_args!("{disk}\n")),
        Err(e) => c.styled(
            Ink::Error,
            format_args!("Disk write failed: {e}. The change is in RAM only.\n"),
        ),
    }
}

fn format(c: &mut Console, kb: &mut Keyboard, storage: &mut Storage, args: &str) {
    if !args.is_empty() {
        c.text(Ink::Error, "Try format without arguments.\n");
        return;
    }
    if let Err(message) = storage.can_format() {
        fail(c, message);
        return;
    }
    c.text(Ink::Command, "Format the empty data disk?");
    c.text(Ink::Plain, "  Files in RAM will be saved on it.\n");
    c.text(Ink::Dim, "Press Y to continue. Any other key cancels.\n");
    c.flush();
    if !matches!(hardware::key(kb), Key::Text(b'y' | b'Y')) {
        c.text(Ink::Dim, "Format canceled. Nothing was written.\n");
        return;
    }
    match storage.format() {
        Ok(()) => c.text(Ink::Dim, "Disk formatted. Saves now go to the disk.\n"),
        Err(e) => c.styled(Ink::Error, format_args!("Format failed: {e}.\n")),
    }
}

/// Ask before ending the session. Only Y continues. Any other key, including
/// a repeated Enter from the command line, cancels.
fn confirm(c: &mut Console, kb: &mut Keyboard, storage: &Storage, question: &str) -> bool {
    c.text(Ink::Command, question);
    if storage.last_error().is_some() {
        c.text(
            Ink::Error,
            "  The last disk write failed. Changes may be lost.\n",
        );
    } else if storage.durable() {
        c.text(Ink::Plain, "  Files are saved on the disk.\n");
    } else {
        match storage.files.file_count() {
            0 => c.text(Ink::Plain, "  No files in RAM.\n"),
            1 => c.text(Ink::Plain, "  1 file in RAM will be lost.\n"),
            n => {
                let _ = writeln!(c, "  {n} files in RAM will be lost.");
            }
        }
    }
    c.text(Ink::Dim, "Press Y to continue. Any other key cancels.\n");
    c.flush();
    matches!(hardware::key(kb), Key::Text(b'y' | b'Y'))
}

fn reboot(
    c: &mut Console,
    kb: &mut Keyboard,
    storage: &mut Storage,
    machine: &platform::Discovery,
    args: &str,
) {
    let acpi = machine.as_ref().map_err(|&e| e).and_then(|p| p.reset);
    let plan = match realos::power::plan(acpi, args) {
        Ok(plan) => plan,
        Err(Refusal::Usage) => {
            c.text(Ink::Error, "Try reboot, reboot acpi or reboot i8042.\n");
            return;
        }
        Err(Refusal::NoAcpi(reason)) => {
            c.styled(Ink::Error, format_args!("No ACPI reset: {reason}.\n"));
            return;
        }
    };
    if !confirm(c, kb, storage, "Restart RealOS?") {
        c.text(Ink::Dim, "Restart canceled.\n");
        return;
    }
    storage.park();
    for &step in plan.steps() {
        match step {
            Restart::Acpi(r) => {
                let _ = writeln!(
                    c,
                    "Restarting via ACPI reset register {:#06x} <- {:#04x}",
                    r.port, r.value
                );
            }
            Restart::I8042 => c.text(Ink::Plain, "Restarting via i8042 reset line\n"),
        }
        c.flush();
        match power::restart(step) {
            Ok(()) => c.text(Ink::Error, "Still running after the request.\n"),
            Err(e) => c.styled(Ink::Error, format_args!("{e}\n")),
        }
    }
    storage.resume();
    c.text(Ink::Error, "Restart failed. Files are unchanged.\n");
}

fn shutdown(
    c: &mut Console,
    kb: &mut Keyboard,
    storage: &mut Storage,
    machine: &platform::Discovery,
    args: &str,
) {
    if !args.is_empty() {
        c.text(Ink::Error, "Try shutdown without arguments.\n");
        return;
    }
    let soft = match machine
        .as_ref()
        .map_err(|&e| e.into())
        .and_then(|p| p.soft_off)
    {
        Ok(soft) => soft,
        Err(reason) => {
            c.styled(Ink::Error, format_args!("No ACPI power-off: {reason}.\n"));
            return;
        }
    };
    if !confirm(c, kb, storage, "Shut down RealOS?") {
        c.text(Ink::Dim, "Shutdown canceled.\n");
        return;
    }
    let _ = writeln!(
        c,
        "Shutting down via ACPI S5, PM1a {:#06x} type {}",
        soft.a.control, soft.a.sleep_type
    );
    c.flush();
    storage.park();
    let reason = power::power_off(soft);
    storage.resume();
    c.styled(
        Ink::Error,
        format_args!("Shutdown failed: {reason}. Files are unchanged.\n"),
    );
}
