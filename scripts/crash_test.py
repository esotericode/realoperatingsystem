"""Check injected faults, CPU entry stacks and regular-kernel failures."""
import re
import shutil
import subprocess
import time

from smoke import Machine, TARGET

ROOT = TARGET / "diagnostics"
ELF = ROOT / "x86_64-unknown-none/release/realos"
CASES = {
    "page": ("Page fault    /    vector 14", "Failed to read", "0x0000000000000000   (CR2)"),
    "stack": ("Kernel stack guard hit", "Failed to write", "Page fault (IST 2)",
              "Thread    1 (shell)"),
    # A thread overflows its stack once the shell waits for a key.
    "thread-stack": ("Thread stack guard hit", "Failed to write", "Page fault (IST 2)",
                     "Thread    3 (fault)"),
    # A thread may not sleep while it holds a lock.
    "thread-lock": ("Rust kernel panic", "a thread blocked while holding a lock",
                    "kernel/threads.rs", "Thread    3 (fault)"),
    "double": ("Double fault    /    vector 8", "Double fault (IST 1)", "Last CR2"),
    "write": ("Failed to write memory. Permission denied.", "Page fault (IST 2)"),
    "tables": ("Failed to write memory. Permission denied.", "Page fault (IST 2)"),
    "execute": ("Failed to execute memory. Permission denied.", "Page fault (IST 2)"),
    "alias": ("Failed to read memory. Page not mapped.", "Page fault (IST 2)"),
    "heap": ("Failed to write memory. Page not mapped.", "Page fault (IST 2)"),
    "oom": ("Rust kernel panic", "memory allocation of 1073741824 bytes failed"),
    "invalid": ("Invalid instruction    /    vector 6", "could not execute"),
    "early": ("Rust kernel panic", "Console has not started yet", "kernel/crash.rs"),
    "panic": ("Rust kernel panic", "Diagnostic test panic", "kernel/crash.rs",
              "CPU       0 of 4    /    other CPUs stopped: 3", "Thread    1 (shell)"),
    # The last of four CPUs fails while the boot CPU waits for a key.
    "cpu-panic": ("Rust kernel panic", "Diagnostic test panic on another CPU",
                  "CPU       3 of 4    /    other CPUs stopped: 3"),
    # The boot CPU fails and the last CPU ignores the stop request.
    "deaf": ("Rust kernel panic", "Diagnostic test panic",
             "CPU       0 of 4    /    other CPUs that did not stop: 1"),
    # The reporter faults after the report. That CPU must stop silently.
    "second": ("Rust kernel panic", "First of two failures", "kernel/crash.rs"),
    # The local timer is masked after the commit, so its interrupt never comes.
    "silent-timer": ("Rust kernel panic", "No timer interrupt via x2APIC + I/O APIC one-shot",
                     "kernel/hardware.rs"),
}
STAGES = {"early": "Console setup", "silent-timer": "Timer setup"}
# Other cases run on one CPU, which the report names alone.
CPUS = {"panic": 4, "cpu-panic": 4, "deaf": 4, "second": 2}


def with_cmdline(source, image, cmdline, elf=None):
    """Copy an image, set the kernel command line and optionally the ELF."""
    config = ROOT / "limine.conf"
    shutil.copyfile(source, image)
    config.write_text((TARGET / "limine.conf").read_text() + f"    cmdline: {cmdline}\n")
    for src, dest in (((elf, "realos.elf"),) if elf else ()) + ((config, "limine.conf"),):
        subprocess.run(["mcopy", "-o", "-i", image, src, f"::/{dest}"], check=True)


def test(case, expected):
    image = ROOT / f"{case}.img"
    with_cmdline(TARGET / "realos.img", image, case, ELF)
    try:
        stage = STAGES.get(case, "Interactive shell")
        cpus = CPUS.get(case, 1)
        if cpus == 1:
            expected = (*expected, "CPU       0 of 1\n")
        check_report(case, image, ELF, "q35", stage, expected, cpus=cpus)
    finally:
        image.unlink(missing_ok=True)


def check_report(case, image, elf, machine, stage, expected, qemu_args=(), cpus=1):
    vm = Machine(image, ROOT / f"{case}.log", machine=machine, qemu_args=qemu_args,
                 REALOS_CPUS=str(cpus))
    try:
        if case == "nmi":
            vm.until("ready\n", timeout=25)
            vm.do("inject-nmi")
        deadline = time.monotonic() + 25
        while "REPORT COMPLETE" not in vm.log():
            if vm.process.poll() is not None or time.monotonic() > deadline:
                raise RuntimeError(vm.log())
            time.sleep(.04)
        report = vm.log().split("REALOS HALTED\n")[-1]
        for token in (*expected, stage, "Photograph this screen"):
            assert token in report, report
        notes = subprocess.check_output(["readelf", "-n", elf], text=True)
        digest = re.search(r"Build ID: ([0-9a-f]{16})", notes)[1]
        assert digest in report, "crash report has the wrong build ID"
        if case == "thread-stack":
            # The guard below thread slot 2: the shell is slot 0, idle slot 1.
            bottom = 0xffff_fffd_0000_0000 + 2 * 128 * 1024 + 4096
            assert f"Address   {bottom - 8:#018x}" in report, report
        if case in ("stack", "write", "tables"):
            symbols = subprocess.check_output(["nm", "-n", elf], text=True)
            name, delta = {"stack": ("kernel_bottom", -8), "write": ("text_start", 0),
                           "tables": ("tables_start", 0)}[case]
            symbol = re.search(r"^([0-9a-f]+) . " + name + "$", symbols, re.M)[1]
            assert f"Address   {int(symbol, 16) + delta:#018x}" in report, report
        if case in ("page", "invalid", "stack", "write", "tables", "alias", "thread-stack"):
            rip = re.search(r"RIP  (0x[0-9a-f]{16})", report)[1]
            location = subprocess.check_output(["addr2line", "-e", elf, rip], text=True).strip()
            source = "kernel/threads.rs:" if case.startswith("thread") else "kernel/crash.rs:"
            assert source in location, location
            print(f"{case} at {rip} ({location})", flush=True)
        if case in ("second", "cpu-panic", "deaf", "nmi"):
            # Only one CPU reports, even when several fail or receive an NMI.
            time.sleep(.5)
            assert vm.log().count("REALOS HALTED") == 1, vm.log()
            assert "Invalid instruction" not in vm.log(), vm.log()
        first = vm.pixels(f"crash-{case}")
        assert bytes.fromhex("ff897c") in first[0], "missing crash headline"
        assert bytes.fromhex("ffcc89") in first[1], "missing recovery hint"
        vm.key("ret")
        assert first == vm.pixels(), "halted screen changed"
        print(f"{case} report passed", flush=True)
    finally:
        vm.close()


def sharing_faults():
    """One fault class per run so each must change the final verdict."""
    for case in ("heap-check", "clock-check", "clock-skew", "cpu-failures"):
        image = ROOT / f"{case}.img"
        with_cmdline(TARGET / "realos.img", image, case, ELF)
        args = ("-cpu", "max,-x2apic") if case == "cpu-failures" else ()
        vm = Machine(image, ROOT / f"{case}.log", REALOS_CPUS="4", qemu_args=args)
        try:
            vm.until("ready\n", timeout=45)
            boot = vm.log()
            offset = len(boot)
            if case == "cpu-failures":
                # One unavailable ICR, then one CPU with a masked timer.
                # The boot CPU must still take interrupts and start CPU 3.
                assert "CPU 1 failed: xAPIC command still pending" in boot, boot
                assert "CPU 2 failed: no local timer interrupt" in boot, boot
                assert "2 of 4 started CPUs online, 1 idle" in boot, boot
                vm.command("cpus test", "Sharing checks passed.", timeout=45)
                assert "Testing 2 online CPUs. 2 offline." in vm.log()[offset:], vm.log()
                assert "100 of 100 jobs answered" in vm.log()[offset:], vm.log()
            else:
                assert "4 of 4 started CPUs online" in boot, boot
                vm.command("cpus test", "Sharing checks failed.", timeout=45)
                report = vm.log()[offset:]
                assert "Sharing checks passed." not in report, report
                if case == "heap-check":
                    # CPU 0 and CPU 2 each changed one byte in one block.
                    assert "2 overwritten blocks" in report, report
                    assert "no block overwritten" not in report, report
                    assert "TSC agrees across 4 CPUs" in report, report
                elif case == "clock-skew":
                    for log in (boot, report):
                        assert "TSC behind by up to" in log and "TSC agrees" not in log, log
                    assert "300 of 300 jobs answered" in report, report
                else:
                    # CPU 3 returned a ticket without taking any readings.
                    for log in (boot, report):
                        assert "clock check incomplete: missing cross-CPU samples" in log, log
                        assert "TSC agrees" not in log, log
                    assert "no block overwritten, all freed" in report, report
            offset = len(vm.log())
            vm.command("selftest", "press Space", timeout=60)
            report = vm.log()[offset:]
            label = {"heap-check": "Heap", "cpu-failures": "CPUs"}.get(case, "Clock")
            assert f"FAIL  {label}" in report, report
            vm.key("esc")
            vm.until("Hardware test closed.", offset)
            assert " passed    " not in vm.log()[offset:], vm.log()
            print(f"{case} regression passed", flush=True)
        finally:
            vm.close()
            image.unlink(missing_ok=True)


if __name__ == "__main__":
    sharing_faults()
    for name, checks in CASES.items():
        test(name, checks)

    # Remove real emulated devices, without fault-test code in the kernel.
    normal = TARGET / "x86_64-unknown-none/release/realos"
    check_report("no-tsc", TARGET / "realos.img", normal, "q35", "Processor check",
                 ("Processor lacks TSC.", "before the clock"), ("-cpu", "max,-tsc"))
    # Released CPUs halt before calibration. Without a clock, the reporter
    # still stops them and bounds its wait.
    check_report("no-clock", TARGET / "realos.img", normal, "q35,hpet=off,pit=off",
                 "Clock calibration", ("No usable TSC calibration", "before the clock",
                                       "CPU       0 of 4    /    other CPUs stopped: 3"), cpus=4)
    check_report("no-keyboard", TARGET / "realos.img", normal, "q35,i8042=off",
                 "i8042 keyboard setup", ("i8042 status port unavailable (0xff)",))
    # The APIC shell no longer needs the PIT. The PIC diagnostic path still
    # does, which keeps a real failed timer delivery.
    pic = ROOT / "pic.img"
    with_cmdline(TARGET / "realos.img", pic, "irq=pic")
    try:
        check_report("no-timer", pic, normal, "q35,pit=off",
                     "Timer setup", ("No timer ticks via 8259 PIC",))
    finally:
        pic.unlink(missing_ok=True)
    # QEMU delivers the NMI to every CPU at once. One reports.
    check_report("nmi", TARGET / "realos.img", normal, "q35",
                 "Interactive shell", ("Non-maskable interrupt", "NMI (IST 3)",
                                       "of 4    /    other CPUs stopped: 3"), cpus=4)
