"""Boot all four entries of the same unmodified virtual USB stick."""
import re
import subprocess
import time

from smoke import (Machine, TARGET, flight_without_typing, frame_use, idle_without_timer,
                   protections, selftest, threads)
from usb_image import OUTPUT

MINT = bytes.fromhex("72edcf")
VERSION = OUTPUT.resolve().stem.removeprefix("RealOS-v")


def menu(vm):
    # Wait for the Limine wordmark on screen, independent of firmware speed.
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        if MINT in vm.pixels()[0]:
            assert "[boot]" not in vm.log(), "missed the menu"
            return
    raise RuntimeError(f"Boot menu missing. Serial log:\n{vm.log()}")


def probe(vm, missing):
    if not missing:
        vm.pixels("usb-menu")
    vm.until("[probe] complete", timeout=20)
    log = vm.log()
    notes = subprocess.check_output(
        ["readelf", "-n", TARGET / "x86_64-unknown-none/release/realos"], text=True)
    digest = re.search(r"Build ID: ([0-9a-f]{16})", notes)[1]
    expected = ("Keyboard flag clear. Keyboard not tested here.", "FADT i8042   not advertised",) if missing else (
        "CPUs enabled 8    Running 1", "FADT i8042   advertised", "Hardware check complete.")
    for token in (f"Hardware check    v{VERSION}", f"Build {digest}    WP + NX",
                  "Timer        GSI 2 ", "Keyboard     GSI 1 ", "Reset        I/O ",
                  "Power off    PM1a ", "Clock        CMOS RTC", *expected):
        assert token in log, log
    if missing:
        for token in ("Monotonic      Unavailable", "no CPUID leaf 15h", "no HPET table",
                      "no PIT status port"):
            assert token in log, log
    else:
        assert "Monotonic      TSC " in log and "measured by HPET" in log, log
    assert "[boot] Interrupt routing" not in log and "ready\n" not in log
    first = vm.pixels("usb-missing" if missing else "usb-probe")
    assert MINT in first[0] and MINT in first[1] and bytes.fromhex("ffcc89") in first[0]
    vm.key("ret")
    assert first == vm.pixels(), "report did not remain on screen"
    print(f"Hardware report for build {digest} passed" +
          (" without keyboard or PIT" if missing else ""), flush=True)


def shell(vm, legacy):
    for _ in range(2 if legacy else 1):
        vm.key("down")
        time.sleep(.15)
    vm.key("ret")
    vm.until("ready\n", timeout=20)
    assert "[irq] timer verified" in vm.log()
    assert f"Welcome to RealOS  v{VERSION}" in vm.log()
    assert "[kbd] keyboard acknowledged scanning" in vm.log()
    vm.command("clear")
    tables = protections(vm)
    vm.command("clear")
    vm.command("acpi", "Active IRQs  8259 PIC" if legacy else " + I/O APIC")
    if legacy:
        assert "[irq] fallback: PIC selected at boot" in vm.log()
    else:
        assert "CPUs enabled 8    Running 8" in vm.log()
        assert "[smp] 8 of 8 started CPUs online, 7 idle" in vm.log(), vm.log()
    vm.command("stress 256", "MiB reserved")
    assert "Verified and released 256 frames" in vm.log()
    free, managed, heap = frame_use(vm.log())
    assert managed - free == tables + heap, (free, managed, tables, heap)
    vm.command("uptime", "Uptime:")
    vm.pixels("usb-pic" if legacy else "usb-apic")
    vm.command("echo awake", "\nawake\n")
    selftest(vm, 1 if legacy else 8, legacy=legacy,
             screenshot="selftest-pic" if legacy else "selftest-usb")
    if legacy:
        vm.command("acpi", "Wake timer   PIT every 10 ms")
    else:
        idle_without_timer(vm, "Local APIC one-shot")
    vm.command("clear")
    flight_without_typing(vm, "usb-pic-flight" if legacy else "usb-apic-flight")
    if not legacy:
        idle_without_timer(vm, "Local APIC one-shot")
    # The PIT's periodic tick ends slices on the PIC path.
    threads(vm, None if legacy else "Local APIC one-shot")
    print(f"{'PIC' if legacy else 'APIC'} shell passed with {managed} managed frames", flush=True)


def keyboard(vm):
    for _ in range(3):
        vm.key("down")
        time.sleep(.15)
    vm.key("ret")
    vm.until("Try the A key", timeout=20)
    assert f"Keyboard check    v{VERSION}" in vm.log()
    assert "[boot] Clock calibration" not in vm.log()
    assert "[boot] Interrupt routing" not in vm.log() and "[boot] Timer setup" not in vm.log()
    vm.key("a")
    vm.until("0x1e    down    a")
    vm.until("0x9e    up")
    vm.key("left")
    vm.until("Left")
    vm.pixels("usb-keyboard")
    vm.key("esc")
    vm.until("Keyboard test ended.")
    print("Polled USB menu keyboard check passed without the PIT", flush=True)


def test(mode, cpus, ram):
    machine = {"missing": "q35,i8042=off,pit=off,hpet=off", "keyboard": "q35,pit=off,hpet=off"}.get(mode, "q35")
    vm = Machine(OUTPUT.resolve(), TARGET / f"usb-{mode}.log",
                 machine=machine, REALOS_USB="1", REALOS_CPUS=str(cpus), REALOS_RAM=ram)
    try:
        menu(vm)
        if mode in ("probe", "missing"):
            probe(vm, mode == "missing")
        elif mode == "keyboard":
            keyboard(vm)
        else:
            shell(vm, mode == "pic")
    finally:
        vm.close()


if __name__ == "__main__":
    assert OUTPUT.resolve().name == f"RealOS-v{VERSION}.raw"
    assert re.fullmatch(r"\d+\.\d+\.\d+-b\d{4,}", VERSION)
    assert OUTPUT.resolve().with_suffix(".elf").read_bytes() == (TARGET / "x86_64-unknown-none/release/realos").read_bytes()
    test("probe", 8, "1G")
    test("apic", 8, "1G")
    # Not 128M: OVMF and Limine need about 126 MiB before the kernel loads.
    test("pic", 1, "256M")
    test("keyboard", 1, "256M")
    test("missing", 1, "256M")
