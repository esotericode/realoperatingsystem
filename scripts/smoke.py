#!/usr/bin/env python3
"""Drive the emulated keyboard and inspect both VGA pixels and guest serial output."""

import hashlib
import json
import os
import re
import struct
import subprocess
import tempfile
import time
from datetime import datetime, timedelta
from pathlib import Path

TARGET = Path("target").resolve()
LOG = TARGET / "serial.log"


class Machine:
    # QEMU exits on a guest reset unless the test expects one.
    def __init__(self, image=TARGET / "realos.img", log=LOG, *, machine="q35",
                 reboot=False, qemu_args=(), **options):
        self.serial = log
        self.serial.unlink(missing_ok=True)
        self.events = []
        self.process = subprocess.Popen(
            ["scripts/qemu", "-display", "none", "-serial", f"file:{self.serial}", "-qmp", "stdio",
             *([] if reboot else ["-no-reboot"]), *qemu_args],
            env={**os.environ, "REALOS_DISK": "", "REALOS_CREATE_DISK": "0", "REALOS_DRIVE": "",
                 "REALOS_IMAGE": str(image), "REALOS_MACHINE": machine, **options},
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
        )
        self.read()
        self.do("qmp_capabilities")

    def read(self):
        line = self.process.stdout.readline()
        if not line:
            raise RuntimeError(f"QEMU stopped. See {self.serial}")
        return json.loads(line)

    def do(self, name, **args):
        print(json.dumps({"execute": name, "arguments": args}),
              file=self.process.stdin, flush=True)
        while True:
            result = self.read()
            if "event" in result:
                self.events.append(result)
            else:
                if "error" in result:
                    raise RuntimeError(result)
                return result["return"]

    def drain(self, timeout=15):
        """Wait for QEMU to exit and record the events it sent first."""
        self.process.wait(timeout=timeout)
        for line in self.process.stdout:
            message = json.loads(line)
            if "event" in message:
                self.events.append(message)

    def guest_events(self, name):
        """Count events of this kind that the guest itself requested."""
        self.do("query-status")
        return sum(e["event"] == name and e.get("data", {}).get("guest") is True
                   for e in self.events)

    def log(self):
        return self.serial.read_text(errors="replace") if self.serial.exists() else ""

    def until(self, token, offset=0, timeout=4):
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            s = self.log()
            if "REALOS HALTED" in s or self.process.poll() is not None:
                break
            if token in s[offset:]:
                return
            time.sleep(.03)
        raise RuntimeError(f"Missing {token!r}. Serial log:\n{self.log()}")

    def key(self, *codes):
        keys = [{"type": "qcode", "data": code} for code in codes]
        self.do("send-key", keys=keys, **{"hold-time": 12})
        time.sleep(.028)

    def type(self, s):
        for k in s:
            if k.isupper():
                self.key("shift", k.lower())
            else:
                self.key({" ": "spc", "\n": "ret", "\b": "backspace", ".": "dot",
                          "/": "slash", ",": "comma"}.get(k, k))

    def type_fast(self, text, batch=4):
        """Inject lowercase text a few keys per QMP call. QEMU's PS/2 queue
        holds 16 bytes and each key needs two. Pause after each line so the
        guest can scroll the editor before the next one arrives."""
        assert re.fullmatch(r"[a-z0-9 ./\n]*", text), "type_fast has no Shift"
        for line in text.splitlines(keepends=True):
            for i in range(0, len(line), batch):
                events = [
                    {"type": "key", "data": {"down": down, "key": {
                        "type": "qcode", "data": {" ": "spc", "\n": "ret", ".": "dot", "/": "slash"}.get(k, k)}}}
                    for k in line[i:i + batch] for down in (True, False)
                ]
                self.do("input-send-event", events=events)
                time.sleep(.008)
            time.sleep(.06)

    def command(self, line, expected=None, timeout=4):
        offset = len(self.log())
        self.type(line + "\n")
        self.until(expected or f"$ {line}\n", offset, timeout)

    def pixels(self, name=None):
        # PPM gives us a dependency-free pixel comparison, independent of PNG
        # metadata. Save selected frames for visual inspection as well.
        time.sleep(.12)
        path = TARGET / "screen.ppm"
        self.do("screendump", filename=str(path), format="ppm")
        header, size, depth, rgb = path.read_bytes().split(b"\n", 3)
        assert header == b"P6" and depth == b"255"
        width, height = map(int, size.split())
        assert len(rgb) == width * height * 3
        if name:
            self.do("screendump", filename=str(TARGET / f"{name}.png"), format="png")
        banner = width * min(width * 112 // 512, height * 2 // 5) * 3
        return rgb[:banner], rgb[banner:]

    def close(self):
        if self.process.poll() is None:
            self.do("quit")
        self.process.wait(timeout=5)


def files(vm):
    vm.command("ls", "No files. Try edit notes.txt")
    vm.command("edit", "Editor opened new file")
    blank = vm.pixels("editor-new")
    note = "Field notes\n\nThe stars move faster when I press Space.\nNext stop is the Dell."
    vm.type(note)
    assert vm.pixels("editor") != blank
    vm.key("ctrl", "s")
    vm.until(f"Saved {len(note)} bytes in RAM")
    vm.pixels("saved")
    vm.key("esc")
    vm.until("Editor closed")
    vm.command("ls", f"{len(note)} bytes")
    vm.command("cat notes.txt", note + "\n")
    vm.command("edit notes.txt", "Editor opened")
    vm.type("discard")
    vm.key("esc")
    vm.until("Confirm discard")
    vm.pixels("discard")
    offset = len(vm.log())
    vm.key("esc")
    vm.until("Editor closed\nDiscarded unsaved changes to notes.txt.\n", offset)
    vm.command("cat notes.txt", "$ cat notes.txt\n" + note + "\n")
    # Closing a new file without typing says that nothing was created.
    vm.command("edit nothing.txt", "Editor opened new file")
    offset = len(vm.log())
    vm.key("esc")
    vm.until("Editor closed\nNothing saved. nothing.txt was not created.\n", offset)
    vm.command("cat nothing.txt", "No such file or directory.")
    vm.command("edit notes.txt", "Editor opened")
    vm.key("end")
    vm.type(" 2")
    vm.key("ctrl", "s")
    vm.until(f"Saved {len(note)+2} bytes in RAM")
    offset = len(vm.log())
    vm.key("esc")
    vm.until("Editor closed", offset)
    vm.command("cat notes.txt", note.replace("notes", "notes 2") + "\n")
    vm.command("edit scroll.txt", "Editor opened")
    # Exercise both viewport axes and check that navigation does not edit.
    long_text = "a"*124 + "\n"*34 + "end"
    vm.type(long_text)
    vm.key("home")
    vm.key("up")
    vm.key("ctrl", "s")
    vm.until(f"Saved {len(long_text)} bytes in RAM")
    offset = len(vm.log())
    vm.key("esc")
    vm.until("Editor closed", offset)
    vm.command("cat scroll.txt", long_text + "\n")
    vm.command("rm notes.txt", "Removed from RAM.")
    vm.command("cat notes.txt", "No such file or directory.")
    print("Create, save, reopen, discard, update and remove passed", flush=True)

    # A document larger than the old 4 KiB limit lives on the kernel heap.
    before = heap_used(vm)
    long_note = "".join(f"line {i:03} of a long field note about the night sky.\n"
                        for i in range(1, 91))
    assert len(long_note) > 4096
    vm.command("edit long.txt", "Editor opened")
    vm.type_fast(long_note)
    vm.key("ctrl", "s")
    vm.pixels("long-note")
    vm.until(f"Saved {len(long_note)} bytes in RAM", timeout=20)
    offset = len(vm.log())
    vm.key("esc")
    vm.until("Editor closed", offset)
    vm.command("about", "Keyboard queue overflows: 0")
    vm.command("ls", f"{'long.txt':<26} {len(long_note):>7} bytes")
    vm.command("edit long.txt", "Editor opened")
    offset = len(vm.log())
    vm.key("esc")
    vm.until("Editor closed", offset)
    vm.command("cat long.txt", "$ cat long.txt\n" + long_note)
    saved = heap_used(vm)
    assert saved >= before + len(long_note) // 1024, (before, saved)
    vm.command("stress 256", "Verified and released 256 frames")
    vm.command("rm long.txt", "Removed from RAM.")
    assert heap_used(vm) == before, "removing the file did not free its heap block"
    print(f"Long note of {len(long_note)} bytes saved, reopened and freed on the heap", flush=True)


def directories(vm):
    """Nested directories, paths from elsewhere, refusals and cleanup."""
    # A path wider than the screen must leave the title's dirty indicator
    # visible. Compare just the heading, excluding document and footer.
    vm.command("display", "Console cell")
    width = int(re.search(r"display (\d+)x", vm.log())[1])
    cell = int(re.search(r"Console cell \d+ x (\d+) pixels", vm.log())[1])
    heading = width * 2 * cell * 3
    offset = len(vm.log())
    vm.type_fast("edit " + "./" * 110 + "test.txt\n")
    vm.until("Editor opened new file", offset)
    new_title = vm.pixels()[0][:heading]
    vm.type("xy")
    unsaved = vm.pixels()[0][:heading]
    assert unsaved != new_title, "long path hid the unsaved marker"
    vm.key("ctrl", "s")
    vm.until("Saved 2 bytes in RAM", offset)
    saved = vm.pixels()[0][:heading]
    assert saved not in (new_title, unsaved), "long path hid the saved state"
    vm.type("z")
    assert vm.pixels()[0][:heading] == unsaved
    vm.key("ctrl", "s")
    vm.until("Saved 3 bytes in RAM", offset)
    assert vm.pixels()[0][:heading] == saved
    vm.key("esc")
    vm.until("Editor closed", offset)
    vm.command("rm test.txt", "Removed from RAM.")
    vm.command("pwd", "$ pwd\n/\n")
    vm.command("mkdir notes", "Directory created in RAM.")
    vm.command("mkdir notes", "That name is already in use.")
    vm.command("mkdir notes/2026", "Directory created in RAM.")
    vm.command("mkdir a/b", "No such file or directory.")
    vm.command("cd notes/2026")
    vm.command("pwd", "$ pwd\n/notes/2026\n")
    vm.pixels("directory-prompt")
    entry = "First night in a directory."
    vm.command("edit day1.txt", "Editor opened")
    vm.type(entry)
    vm.key("ctrl", "s")
    vm.until(f"Saved {len(entry)} bytes in RAM")
    offset = len(vm.log())
    vm.key("esc")
    vm.until("Editor closed", offset)
    vm.command("cd")
    vm.command("ls notes", "$ ls notes\n/notes    in RAM, lost on reboot\n2026/\n")
    vm.command("cat notes/2026/day1.txt", entry + "\n")
    vm.command("cd notes")
    vm.command("cat ../notes/./2026/day1.txt", entry + "\n")
    # Edit by path from another directory, then read it from its own.
    vm.command("edit 2026/day1.txt", "Editor opened")
    vm.key("end")
    vm.type(" Clear sky.")
    vm.key("ctrl", "s")
    vm.until(f"Saved {len(entry) + 11} bytes in RAM")
    offset = len(vm.log())
    vm.key("esc")
    vm.until("Editor closed", offset)
    vm.command("cd 2026/day1.txt", "Not a directory.")
    vm.command("cd nowhere", "No such file or directory.")
    vm.command("rm 2026", "Directory not empty.")
    # Files in directories count toward the restart warning.
    vm.command("reboot", "Restart RealOS?  2 files in RAM will be lost.\n")
    vm.key("n")
    vm.until("Restart canceled.")
    # A canceled edit creates nothing.
    vm.command("edit draft.txt", "Editor opened new file")
    vm.type("never saved")
    vm.key("esc")
    vm.until("Confirm discard")
    offset = len(vm.log())
    vm.key("esc")
    vm.until("Editor closed\nDiscarded. draft.txt was not created.\n", offset)
    offset = len(vm.log())
    vm.command("ls", "/notes    in RAM, lost on reboot\n2026/\n")
    vm.command("cd 2026")
    assert "draft.txt" not in vm.log()[offset:], vm.log()[offset:]
    vm.command("cat day1.txt", entry + " Clear sky.\n")
    vm.command("rm .", "You are in that directory.")
    vm.command("rm day1.txt", "Removed from RAM.")
    vm.command("cd ..")
    vm.command("rm 2026", "Removed from RAM.")
    vm.command("cd /")
    vm.command("rm notes", "Removed from RAM.")
    offset = len(vm.log())
    vm.command("ls", "/    in RAM, lost on reboot\n")
    vm.command("echo listed", "\nlisted\n")
    assert "notes/" not in vm.log()[offset:], vm.log()[offset:]
    print("Directories, paths, refusals, file count and cleanup passed", flush=True)


def heap_used(vm):
    offset = len(vm.log())
    vm.command("memory", "MiB reserved")
    return int(re.findall(r"Kernel heap +(\d+) KiB used", vm.log()[offset:])[-1])


def frame_use(text):
    """Free, managed and fixed frames from the last memory status in text:
    the heap's, other CPUs' stacks and thread stacks, which stay mapped
    until shutdown."""
    free, managed = map(int, re.findall(r"4 KiB frames +(\d+) free / (\d+) managed", text)[-1])
    heap = int(re.findall(r"Kernel heap +\d+ KiB used / (\d+) MiB reserved", text)[-1])
    stacks = re.findall(r"CPU stacks +\d+ CPUs, (\d+) frames", text)
    threads = re.findall(r"Thread stacks +\d+ slots, (\d+) frames", text)
    return free, managed, heap * 256 + sum(int(found[-1]) for found in (stacks, threads) if found)


THREAD_ROW = re.compile(
    r"^ *(\d+) +(\d+)  (\S+) +(\d+)\.(\d{3}) s +(\d+) +(\d+) +(\d*) +(\S+)$", re.M)


def thread_table(vm):
    """Each listed thread by ID, in table order."""
    offset = len(vm.log())
    vm.command("threads", "slice 10 ms")
    vm.command("echo listed", "\nlisted\n")
    text = vm.log()[offset:].split("$ echo listed")[0]
    rows = {int(m[1]): {"cpu": int(m[2]), "state": m[3], "time": int(m[4]) + int(m[5]) / 1000,
                        "runs": int(m[6]), "preempted": int(m[7]), "work": int(m[8] or 0),
                        "name": m[9]}
            for m in THREAD_ROW.finditer(text)}
    assert int(re.search(r"Threads +(\d+) of 128 slots", text)[1]) == len(rows), text
    return rows


def thread_stacks(vm):
    """Free frames and the thread stack line of the memory command."""
    offset = len(vm.log())
    vm.command("memory", "MiB reserved")
    vm.until("frames\n", offset)
    text = vm.log()[offset:]
    free = int(re.findall(r"4 KiB frames +(\d+) free", text)[-1])
    return free, re.findall(r"Thread stacks +\d+ slots, \d+ frames", text)[-1]


def started(vm, command):
    """Start threads with a shell command and return their IDs."""
    offset = len(vm.log())
    vm.command(command, " with stop ")
    found = re.search(r"Started \w+ threads? (\d+)(?: to (\d+))?\.", vm.log()[offset:])
    first, last = int(found[1]), int(found[2] or found[1])
    return list(range(first, last + 1))


def fairness(vm):
    """A thread that wakes every slice gets no more CPU time than a busy
    one. A policy that ran each woken thread first for a full slice would
    give the napping thread nine tenths. A parked thread's wait ends when
    it is stopped."""
    heap = heap_used(vm)
    [busy] = started(vm, "spin 1")
    [napper] = started(vm, "nap 1")
    before = thread_table(vm)
    offset = len(vm.log())
    vm.type_fast("echo typed beside a napping thread\n")
    vm.until("\ntyped beside a napping thread\n", offset)
    time.sleep(3)
    after = thread_table(vm)
    assert after[napper]["name"] == "nap" and after[busy]["name"] == "spin", after
    spin, nap = (after[n]["time"] - before[n]["time"] for n in (busy, napper))
    assert after[napper]["work"] > before[napper]["work"], (before, after)
    assert min(spin, nap) >= .5 * max(spin, nap), f"spin {spin} s, nap {nap} s"
    vm.command("stop all", "Stopped 2 threads.")
    [parked] = started(vm, "park 1")
    assert thread_table(vm)[parked]["state"] == "waiting"
    # A wait that ignored the request would end only after the shell gave
    # up on it, reporting that the thread has not stopped yet.
    vm.command(f"stop {parked}", "Stopped 1 thread.")
    assert parked not in thread_table(vm)
    assert heap_used(vm) == heap, "a stopped thread kept heap memory"
    return spin, nap


def threads(vm, wake="Local APIC one-shot"):
    """Busy threads share the boot CPU with the shell, which keeps every key.
    Each runnable thread progresses, a sleeping thread wakes on time, and a
    stopped thread gives back its heap memory and its stack slot. A thread
    that wakes often shares the CPU fairly, and a stop ends a wait."""
    rows = thread_table(vm)
    assert [(r["name"], r["state"], r["cpu"]) for r in rows.values()] == [
        ("shell", "running", 0), ("idle", "idle", 0)], rows
    shell, idle = rows
    assert f"[threads] shell is thread {shell}, idle thread {idle} on CPU 0" in vm.log()
    vm.command(f"stop {idle}", "That is a system thread.")
    vm.command("stop 999999", "No such thread.")
    vm.command("stop all", "No threads to stop.")
    vm.command("spin 0", "Try spin or spin N")
    vm.command("nap 129", "Try nap or nap N, with N from 1 to 128.")
    heap = heap_used(vm)
    offset = len(vm.log())
    vm.command("spin 2", "Stop them with stop all.")
    first, second = map(int, re.search(r"Started spin threads (\d+) to (\d+)\.",
                                       vm.log()[offset:]).groups())
    before = thread_table(vm)
    vm.type_fast("echo typed while two threads spin\n")
    vm.until("\ntyped while two threads spin\n", offset)
    vm.command("about", "Keyboard queue overflows: 0")
    vm.command("selftest", "Stop the background threads first.")
    # Frames advance only if the shell's deadline wakes it between slices.
    flight_without_typing(vm, "spin-flight")
    time.sleep(.5)
    after = thread_table(vm)
    for n in (first, second):
        assert after[n]["name"] == "spin" and after[n]["state"] == "ready", after
        for column in ("work", "time", "runs", "preempted"):
            assert after[n][column] > before[n][column], (n, column, before, after)
    assert after[shell]["state"] == "running" and after[idle]["state"] == "idle", after
    assert heap_used(vm) > heap, "spin threads hold no memory"
    free, stacks = thread_stacks(vm)
    vm.command(f"stop {first}", "Stopped 1 thread.")
    assert set(thread_table(vm)) == {shell, idle, second}
    vm.command(f"stop {first}", "No such thread.")
    vm.command("stop all", "Stopped 1 thread.")
    assert set(thread_table(vm)) == {shell, idle}
    assert heap_used(vm) == heap, "a stopped thread kept heap memory"
    # The next threads reuse the stopped threads' slots and stacks.
    offset = len(vm.log())
    vm.command("spin 2", "Stop them with stop all.")
    assert f"Started spin threads {second + 1} to {second + 2}." in vm.log()[offset:]
    vm.command("stop all", "Stopped 2 threads.")
    assert thread_stacks(vm) == (free, stacks), "thread stacks were not reused"
    assert heap_used(vm) == heap
    spin, nap = fairness(vm)
    if wake:
        idle_without_timer(vm, wake)
    print(f"Threads passed: typing, flight and progress with 2 busy threads, "
          f"stop, release and reuse ({stacks}). In 3 s a busy thread got "
          f"{spin:.2f} s and a napping thread {nap:.2f} s. A parked thread "
          f"stopped at once", flush=True)


def protections(vm):
    offset = len(vm.log())
    vm.command("protect", "Kernel protection checks passed.")
    report = vm.log()[offset:]
    assert report.count("Both guards unmapped") == 7, report
    assert "IDT and boot CPU GDT/TSS read only" in report, report
    new = re.search(r"Page tables +(\d+) frames +CR3 (0x[0-9a-f]+)", report)
    switch = re.search(r"replacing (0x[0-9a-f]+) with (0x[0-9a-f]+)", vm.log())
    assert switch[1] != switch[2] == new[2], (switch, new)
    return int(new[1])


def uptime(vm):
    """Bound the instant the command ran using the host's monotonic clock."""
    offset = len(vm.log())
    vm.type("uptime")
    before = time.monotonic()
    vm.key("ret")
    vm.until("s\n", offset)
    after = time.monotonic()
    reply = vm.log()[offset:]
    match = re.search(r"Uptime: (\d+)h (\d\d)m (\d\d)\.(\d{3})s\n", reply)
    assert match, reply
    h, m, sec, ms = map(int, match.groups())
    assert m < 60 and sec < 60
    return before, h * 3600 + m * 60 + sec + ms / 1000, after


def elapsed(first, second):
    # Either sample can fall anywhere between Enter and its response.
    # Truncating each to milliseconds adds <1 ms to the delta error.
    lo = second[0] - first[2] - .001
    hi = second[2] - first[0] + .001
    delta = second[1] - first[1]
    assert 0 < delta and lo <= delta <= hi, (lo, delta, hi)
    return delta


def check_cpu(vm, reference):
    offset = len(vm.log())
    vm.command("cpu", "CPUID flags  SSE2")
    vm.until(f"Sampling     {reference} midpoint", offset)
    reply = vm.log()[offset:]
    for token in ("Required     long mode, NX, TSC", "Switched on  NX, local APIC",
                  "write protection", "Clock        TSC ", f"measured by {reference}",
                  "ps per count"):
        assert token in reply, reply
    if os.environ.get("ACCEL", "tcg") == "tcg":
        vm.until("TSC          not marked invariant", offset)


def timer_irqs(vm):
    """Local APIC and PIT timer interrupts the guest has handled."""
    offset = len(vm.log())
    vm.command("acpi", "Timer IRQs")
    vm.until(" PIT\n", offset)
    found = re.findall(r"Timer IRQs   (\d+) local APIC, (\d+) PIT\n", vm.log()[offset:])
    return tuple(map(int, found[-1]))


def idle_without_timer(vm, wake):
    """Typing commands and waiting at the prompt arm no timer at all."""
    offset = len(vm.log())
    first = timer_irqs(vm)
    assert f"Wake timer   {wake}" in vm.log()[offset:], vm.log()[offset:]
    time.sleep(1.2)
    second = timer_irqs(vm)
    assert first == second and first[1] == 0, (first, second)
    if os.environ.get("ACCEL", "tcg") == "tcg" and "TSC deadline" not in wake:
        # QEMU's own view of the local timer, independent of the guest.
        lapic = vm.do("human-monitor-command", **{"command-line": "info lapic"})
        assert "initial_count = 0 current_count = 0" in lapic, lapic
    return first


def flight_without_typing(vm, name=None):
    """Stars move with no key events, then Esc returns to a live prompt."""
    vm.command("flight", "flight started")
    frame = vm.pixels(name)
    assert vm.pixels() != frame, "flight needed input to advance"
    offset = len(vm.log())
    vm.key("esc")
    vm.until("flight landed", offset)
    vm.command("echo landed", "\nlanded\n")


def no_pit():
    """The normal APIC shell needs no PIT once the local timer wakes it."""
    vm = Machine(machine="q35,pit=off", log=TARGET / "no-pit.log")
    try:
        vm.until("ready\n", timeout=30)
        assert "[irq] timer verified: Local APIC one-shot" in vm.log(), vm.log()
        before = idle_without_timer(vm, "Local APIC one-shot")
        flight_without_typing(vm, "no-pit-flight")
        after = idle_without_timer(vm, "Local APIC one-shot")
        print(f"APIC shell without a PIT passed, {after[0] - before[0]} local timer "
              "interrupts in flight and none while idle", flush=True)
    finally:
        vm.close()


def tsc_deadline():
    """QEMU's TCG lacks the TSC deadline. KVM provides it when present."""
    if not os.access("/dev/kvm", os.R_OK | os.W_OK):
        print("TSC deadline skipped: no usable /dev/kvm", flush=True)
        return
    vm = Machine(log=TARGET / "tsc-deadline.log", ACCEL="kvm")
    try:
        vm.until("ready\n", timeout=30)
        assert "[irq] timer verified: Local APIC TSC deadline" in vm.log(), vm.log()
        before = idle_without_timer(vm, "Local APIC TSC deadline")
        flight_without_typing(vm)
        after = idle_without_timer(vm, "Local APIC TSC deadline")
        print(f"TSC deadline under KVM passed, {after[0] - before[0]} local timer "
              "interrupts in flight and none while idle", flush=True)
    finally:
        vm.close()


def selftest(vm, cpus, *, legacy=False, screenshot=None):
    """Run the same one-screen check as the Dell owner."""
    offset = len(vm.log())
    vm.command("selftest", "press Space", timeout=60)
    time.sleep(1.3)  # Span at least one whole RTC second.
    vm.key("spc")
    vm.until(" skipped\n", offset, timeout=8)
    report = vm.log()[offset:]
    assert report.count(" passed    ") == 1 and "FAIL  " not in report, report
    for label in ("Timer", "Guards", "RAM", "RTC", "Keyboard"):
        assert f"PASS  {label}" in report, report
    assert "0 dropped scan codes" in report, report
    if legacy:
        for label in ("CPUs", "Sharing", "Idle"):
            assert f"SKIP  {label}" in report, report
        assert re.search(r"0 APIC and [1-9]\d* PIT timer IRQs", report), report
        assert "5 passed    0 failed    3 skipped" in report, report
    else:
        assert f"{cpus} enabled, {cpus} started, {cpus} online, {cpus - 1} idle" in report, report
        for label in ("CPUs", "Lock", "Heap", "Clock", "Wakeups", "Idle"):
            assert f"PASS  {label}" in report, report
        jobs = (cpus - 1) * 100
        assert f"{jobs} of {jobs} jobs answered" in report, report
        assert "0 APIC and 0 PIT timer IRQs" in report, report
        assert "11 passed    0 failed    0 skipped" in report, report
    if screenshot:
        vm.pixels(screenshot)
    vm.key("esc")
    vm.until("Hardware test closed.", offset)
    vm.command("echo awake", "\nawake\n")
    print(f"Hardware selftest passed on {cpus} CPUs, legacy={legacy}", flush=True)


def processors(cpus, label, accel="tcg", qemu_args=()):
    """Every CPU QEMU starts comes online, takes tagged work after an IPI
    woke it, agrees on the TSC and passes the sharing checks."""
    vm = Machine(log=TARGET / f"cpus-{label}.log", ACCEL=accel, REALOS_CPUS=str(cpus),
                 qemu_args=qemu_args)
    try:
        vm.until("ready\n", timeout=60)
        log = vm.log()
        assert f"[smp] released {cpus - 1} CPUs" in log, log
        for n in range(1, cpus):
            assert f"[smp] CPU {n} APIC {n}: tagged work done after an IPI woke it" in log, log
        assert re.search(rf"\[smp\] TSC agrees across {cpus} CPUs, [1-9]\d* readings, [1-9]\d* handoffs", log), log
        assert f"[smp] {cpus} of {cpus} started CPUs online, {cpus - 1} idle" in log, log
        assert "[irq] timer verified: Local APIC" in log, log
        mode = "xAPIC" if "-x2apic" in " ".join(qemu_args) else "x2APIC"
        assert f"[irq] {mode} + I/O APIC" in log, log
        vm.command("clear")
        offset = len(vm.log())
        vm.command("cpus", "Processors")
        def idle_rows():
            return re.findall(r"^ +\d+ +\d+ +\d+ +\d+ +\d+  idle$", vm.log()[offset:], re.M)
        end = time.monotonic() + 4
        while len(idle_rows()) < cpus - 1 and time.monotonic() < end:
            time.sleep(.05)
        report = vm.log()[offset:]
        assert f"{cpus} enabled in ACPI, {cpus} started, {cpus} online, {cpus - 1} idle" \
            in report, report
        assert len(idle_rows()) == cpus - 1 and "this CPU" in report, report
        offset = len(vm.log())
        vm.command("cpus test", "Sharing checks passed.", timeout=60)
        report = vm.log()[offset:]
        for row in (f"Lock         {cpus} CPUs x 20000 increments, total {cpus * 20000}",
                    f"Heap         {cpus} CPUs x 5000 steps, no block overwritten, all freed",
                    f"TSC agrees across {cpus} CPUs",
                    f"Wakeups      {100 * (cpus - 1)} of {100 * (cpus - 1)} jobs answered"):
            assert row in report, report
        offset = len(vm.log())
        vm.command("acpi", f"Running {cpus}")
        vm.command("clear")
        tables = protections(vm)
        assert re.search(rf"Other CPUs +{cpus - 1} x 5 stacks +All guards unmapped",
                         vm.log()[offset:]), vm.log()[offset:]
        vm.command("memory", "MiB reserved")
        free, managed, fixed = frame_use(vm.log()[offset:])
        assert f"CPU stacks     {cpus - 1} CPUs, {(cpus - 1) * 48} frames" in vm.log()[offset:]
        assert managed - free == tables + fixed, (free, managed, tables, fixed)
        idle_without_timer(vm, "Local APIC")
        if cpus == 2 or accel == "kvm":
            selftest(vm, cpus)
        if cpus == 2:
            # Jobs on the other CPU and the boot CPU's share still finish
            # while busy threads take turns with the shell.
            vm.command("spin 2", "Stop them with stop all.")
            vm.command("cpus test", "Sharing checks passed.", timeout=60)
            vm.command("stop all", "Stopped 2 threads.")
        print(f"{cpus} CPUs online under {accel.upper()} ({label}): tagged work, IPI wakeups, "
              "TSC agreement, lock, heap and stack accounting passed", flush=True)
    finally:
        vm.close()


def pit_clock():
    vm = Machine(machine="q35,hpet=off", log=TARGET / "pit-clock.log")
    try:
        vm.until("ready\n", timeout=30)
        check_cpu(vm, "PIT")
        assert "HPET         no HPET table" in vm.log()
        first = uptime(vm)
        time.sleep(1.1)
        delta = elapsed(first, uptime(vm))
        print(f"PIT channel 2 calibration passed, guest advanced {delta:.3f} s", flush=True)
    finally:
        vm.close()


def test(vm):
    vm.until("ready\n", timeout=30)
    welcome = vm.pixels("welcome")
    assert welcome[0].startswith(bytes.fromhex("0e1021") * 640), "landscape visible at boot"
    assert bytes.fromhex("72edcf") in b"".join(welcome), "prompt missing"
    vm.type("x")
    assert vm.pixels() != welcome, "character invisible before Enter"
    vm.key("backspace")
    assert vm.pixels() == welcome, "Backspace left stale pixels"
    print("UEFI boot, live prompt and Backspace passed", flush=True)

    vm.command("echo hellp\bo", "$ echo hello\nhello\n")
    vm.type("echo ac")
    vm.key("left")
    vm.type("b\n")
    vm.until("$ echo abc\nabc\n")
    vm.key("up")
    vm.key("end")
    vm.type("d\n")
    vm.until("$ echo abcd\nabcd\n")
    vm.command("")
    vm.command("oops", "Unknown command. Try help.")
    vm.command("clear")
    clean = vm.pixels()
    assert bytes.fromhex("72edcf") in clean[0], "prompt did not reclaim top rows"
    first = uptime(vm)
    time.sleep(1.1)
    elapsed(first, uptime(vm))
    assert "[irq] timer verified: Local APIC one-shot" in vm.log()
    idle_without_timer(vm, "Local APIC one-shot")
    vm.command("clear")
    vm.command("help", "Show these commands")
    assert vm.pixels("help") != clean
    print("Line editing, history, error recovery, help and timer passed", flush=True)

    vm.command("clear")
    vm.command("dmesg", "[16] Interactive shell")
    assert "[02] Processor check" in vm.log() and "[08] Clock calibration" in vm.log()
    assert "[14] Thread scheduler" in vm.log()
    assert "[smp] the boot CPU is the only one" in vm.log()
    vm.command("disk", "No data disk. Files stay in RAM.")
    check_cpu(vm, "HPET")
    vm.command("display", "Console cell")
    vm.pixels("hardware")
    vm.command("clear")
    tables = protections(vm)
    vm.pixels("protection")
    offset = len(vm.log())
    vm.command("memory", "MiB reserved")
    for n in [1, 64, 256]:
        vm.command(f"stress {n}", f"Verified and released {n} frames")
    vm.command("stress 257", "Choose 1 to 256")
    counts = re.findall(r"4 KiB frames +([0-9]+) free / ([0-9]+) managed", vm.log()[offset:])
    assert len(counts) == 4 and len(set(counts)) == 1, counts
    free, managed, heap = frame_use(vm.log()[offset:])
    assert managed - free == tables + heap and heap >= 256, (counts, tables, heap)
    assert "[irq] timer verified" in vm.log()
    vm.command("clear")
    vm.command("acpi", " + I/O APIC")
    for route in ("Timer        GSI 2 ", "Keyboard     GSI 1 "):
        assert route in vm.log()[offset:], vm.log()
    vm.command("stress", "Verified and released 64 frames")
    vm.pixels("platform")
    print("Scratch frame contents, free counts and APIC routing passed", flush=True)
    vm.command("memmap", "Physical memory    page 1/")
    vm.command("memmap 2", "Physical memory    page 2/")
    vm.command("memmap 0", "Choose a memmap page")
    vm.command("keytest", "Keyboard test ")
    vm.type("a")
    vm.until("0x1e    down    a")
    vm.until("0x9e    up")
    vm.key("esc")
    vm.until("Keyboard test ended.")
    print("Firmware, CPU, display, memory map and key events passed", flush=True)

    vm.command("sky", "\nDusk\n")
    day = vm.pixels("dusk")[0]
    vm.command("sky", "\nNight\n")
    night = vm.pixels("night")[0]
    vm.command("sky dawn", "\nDawn\n")
    dawn = vm.pixels("dawn")[0]
    assert len({night, day, dawn}) == 3
    vm.command("sky dusk", "\nDusk\n")
    assert day == vm.pixels()[0]
    vm.command("flight", "flight started")
    frame = vm.pixels("flight")
    assert vm.pixels() != frame, "flight needed input to advance"
    vm.key("right")
    vm.key("up")
    vm.key("spc")
    assert vm.pixels("boost") != frame, "animation stalled"
    vm.key("esc")
    vm.until("flight landed")
    assert vm.pixels()[0] == day, "landscape did not return"
    # The frame deadline is withdrawn when the flight ends.
    idle_without_timer(vm, "Local APIC one-shot")
    vm.command("clear")
    assert vm.pixels()[0] == day, "landscape did not return after clear"
    vm.command("sky off")
    assert vm.pixels("hidden")[0].startswith(bytes.fromhex("0e1021") * 640)
    vm.command("clear")
    assert vm.pixels() == clean, "switching off left stale pixels"
    vm.command("flight", "flight started")
    offset = len(vm.log())
    vm.key("esc")
    vm.until("flight landed", offset)
    vm.command("clear")
    assert vm.pixels() == clean, "flight brought back a hidden landscape"
    print("Optional landscape, all skies and both flight return modes passed", flush=True)

    # Cross row and IRQ ring boundaries, then fill the screen several times.
    vm.command("echo " + "z"*195, "\n" + "z"*195 + "\n")
    # Truncating this at 431 characters would remove a different entry.
    vm.command("mkdir a", "Directory created in RAM.")
    vm.type_fast("rm " + " "*427 + "ab\n")
    vm.until("Line too long. Command canceled.")
    vm.command("ls a", "/a    in RAM, lost on reboot\n")
    vm.command("rm a", "Removed from RAM.")
    for _ in range(4):
        vm.command("help", "Show these commands")
    vm.command("about", "Keyboard queue overflows: 0")
    vm.command("echo still here", "\nstill here\n")
    vm.pixels("scroll")
    vm.command("sky night", "\nNight\n")
    assert vm.pixels()[0] == night, "landscape missing after scrolling"
    vm.command("echo " + "w"*185, "\n" + "w"*185 + "\n")
    vm.command("sky off")
    assert vm.pixels()[0] != night
    vm.key("ctrl", "l")
    assert vm.pixels() == clean, "Ctrl+L failed to restore the empty console"
    vm.command("echo done", "\ndone\n")
    files(vm)
    directories(vm)
    print("Long input, scrolling, clear and continued typing passed", flush=True)
    threads(vm)


VERSION = (TARGET / "realos.img").resolve().stem.removeprefix("RealOS-v")


def fresh_start(vm, command, method):
    """Confirm a restart and require a complete second kernel startup."""
    resets = vm.guest_events("RESET")
    offset = len(vm.log())
    vm.command(command, "Press Y to continue.")
    vm.key("y")
    vm.until(f"Restarting via {method}", offset)
    vm.until("[boot] Framebuffer setup", offset, timeout=30)
    start = vm.log().index("[boot] Framebuffer setup", offset)
    vm.until("ready\n", start, timeout=30)
    attempt = vm.log()[offset:start]
    assert "Still running" not in attempt and attempt.count("Restarting via") == 1, attempt
    assert f"RealOS {VERSION}\n" in vm.log()[offset:], "new kernel has a different build"
    assert vm.guest_events("RESET") == resets + 1, vm.events
    # The second session starts with empty RAM files and a working shell.
    vm.command("ls", "No files. Try edit notes.txt")
    vm.command("echo fresh", "$ echo fresh\nfresh\n")


def restart():
    vm = Machine(log=TARGET / "reboot.log", reboot=True)
    try:
        vm.until("ready\n", timeout=30)
        vm.command("reboot now", "Try reboot, reboot acpi or reboot i8042.")
        vm.command("edit", "Editor opened")
        vm.type("keep me")
        vm.key("ctrl", "s")
        vm.until("Saved 7 bytes in RAM")
        vm.key("esc")
        vm.until("Editor closed")
        # Esc, a repeated Enter or any other key keeps the session.
        for answer in ("esc", "ret", "n"):
            offset = len(vm.log())
            vm.command("reboot", "Restart RealOS?  1 file in RAM will be lost.\n")
            if answer == "esc":
                vm.pixels("reboot-confirm")
            vm.key(answer)
            vm.until("Restart canceled.", offset)
        vm.command("cat notes.txt", "$ cat notes.txt\nkeep me\n")
        assert vm.guest_events("RESET") == 0, vm.events
        fresh_start(vm, "reboot", "ACPI reset register 0x0cf9 <- 0x0f")
        fresh_start(vm, "reboot i8042", "i8042 reset line")
        fresh_start(vm, "reboot acpi", "ACPI reset register")
        print("Restart prompt, cancellation and three fresh sessions passed", flush=True)
    finally:
        vm.close()

    # QEMU's i440fx machine has a revision 1 FADT without a reset register.
    # The shell refuses the explicit ACPI method and falls back by default.
    vm = Machine(log=TARGET / "reboot-pc.log", machine="pc", reboot=True)
    try:
        vm.until("ready\n", timeout=30)
        vm.command("acpi", "Reset        FADT has no reset register\n")
        vm.command("reboot acpi", "No ACPI reset: FADT has no reset register.")
        vm.command("echo still here", "$ echo still here\nstill here\n")
        fresh_start(vm, "reboot", "i8042 reset line")
        print("Restart without an ACPI reset register passed", flush=True)
    finally:
        vm.close()


def clock():
    """Start the RTC just before a leap-day midnight and read it twice."""
    base = datetime(2024, 2, 29, 23, 59, 57)
    started = time.monotonic()
    vm = Machine(log=TARGET / "clock.log", qemu_args=("-rtc", f"base={base:%Y-%m-%dT%H:%M:%S}"))
    try:
        vm.until("ready\n", timeout=30)
        vm.command("acpi", "Clock        CMOS RTC   century at 0x32\n")
        readings = []
        for _ in range(2):
            date_start = time.monotonic()
            vm.command("date", "Firmware clock without a time zone.\n")
            date_end = time.monotonic()
            sample = uptime(vm)
            wall = time.monotonic() - started
            log = vm.log()
            day, shown = re.findall(r"\n(\w{3}) (\d{4}-\d\d-\d\d  \d\d:\d\d:\d\d)\n", log)[-1]
            guest = datetime.strptime(shown, "%Y-%m-%d  %H:%M:%S")
            assert base <= guest <= base + timedelta(seconds=wall + 1), (base, guest, wall)
            assert day == ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"][guest.weekday()], (day, guest)
            readings.append((guest, sample, date_start, date_end))
            if len(readings) == 1:
                time.sleep(2.5)
        first, second = readings
        uptime_step = elapsed(first[1], second[1])
        clock_step = (second[0] - first[0]).total_seconds()
        # RTC precision is one second. Include the observed separation
        # between each date read and the corresponding uptime sample.
        min_gap = second[1][0] - second[3] - (first[1][2] - first[2])
        max_gap = second[1][2] - second[2] - (first[1][0] - first[3])
        assert min_gap - 1.001 <= uptime_step - clock_step <= max_gap + 1.001, readings
        # Freeze updates on this disposable guest's RTC. A plausible,
        # identical pair of samples is insufficient while SET is high.
        def monitor(line):
            return vm.do("human-monitor-command", **{"command-line": line})

        monitor("o/b 0x70 0x0b")
        status_b = int(monitor("i/b 0x71").split("=")[1], 16)
        monitor("o/b 0x70 0x0b")
        monitor(f"o/b 0x71 {status_b | 0x80:#x}")
        vm.command("date", "Clock unavailable: clock updates disabled.")
        monitor("o/b 0x70 0x0b")
        monitor(f"o/b 0x71 {status_b:#x}")
        vm.command("date", "Firmware clock without a time zone.")
        print(f"Clock passed: {readings[0][0]} then {readings[1][0]}", flush=True)
    finally:
        vm.close()


# ACPI_DISABLE values of QEMU's ICH9 (q35) and PIIX4 (i440fx) APM ports.
ACPI_DISABLE = {"q35": 0x03, "pc": 0xf0}


def power_off(machine, legacy):
    """Cancel twice, then confirm. Only a guest power-off request may end QEMU."""
    label = f"{machine}{'-legacy' if legacy else ''}"
    vm = Machine(log=TARGET / f"shutdown-{label}.log", machine=machine)
    try:
        vm.until("ready\n", timeout=30)
        vm.command("acpi", "Power off    PM1a ")
        control = re.search(r"Power off    PM1a (0x[0-9a-f]+)", vm.log())[1]
        hmp = lambda line: vm.do("human-monitor-command", **{"command-line": line})
        if legacy:
            # Emulate firmware that hands off in legacy mode (SCI_EN clear).
            hmp(f"o/b 0xb2 {ACPI_DISABLE[machine]:#x}")
        sci = int(hmp(f"i/h {control}").split("=")[1], 16) & 1
        assert sci == (not legacy), (machine, legacy, sci)
        vm.command("shutdown now", "Try shutdown without arguments.")
        vm.command("edit", "Editor opened")
        vm.type("keep me")
        vm.key("ctrl", "s")
        vm.until("Saved 7 bytes in RAM")
        vm.key("esc")
        vm.until("Editor closed")
        for answer in ("esc", "spc"):
            offset = len(vm.log())
            vm.command("shutdown", "Shut down RealOS?  1 file in RAM will be lost.\n")
            if answer == "esc" and label == "q35":
                vm.pixels("shutdown-confirm")
            vm.key(answer)
            vm.until("Shutdown canceled.", offset)
        vm.command("cat notes.txt", "$ cat notes.txt\nkeep me\n")
        offset = len(vm.log())
        vm.command("shutdown", "Press Y to continue.")
        vm.key("y")
        vm.drain()
        attempt = vm.log()[offset:]
        assert "Shutting down via ACPI S5, PM1a " in attempt and "failed" not in attempt, attempt
        assert vm.process.returncode == 0, vm.process.returncode
        ends = [e["data"] for e in vm.events if e["event"] in ("SHUTDOWN", "RESET")]
        assert ends == [{"guest": True, "reason": "guest-shutdown"}], vm.events
        assert ("[power] ACPI mode enabled" in attempt) == legacy, attempt
        mode = "after leaving legacy mode" if legacy else "from firmware ACPI mode"
        print(f"Shutdown on {machine} passed {mode}", flush=True)
    finally:
        vm.close()


BLOCK = 4096


def image_hash(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def newest_slot(path):
    """Byte offset of the snapshot that the newest RealOS header describes."""
    data = path.read_bytes()
    headers = []
    for index in (0, 1):
        h = data[index * BLOCK:index * BLOCK + 48]
        if h[:8] == b"RealOSfs":
            slot, sequence = struct.unpack_from("<IQ", h, 12)
            slot_blocks = struct.unpack_from("<Q", h, 32)[0]
            headers.append((sequence, (2 + slot * slot_blocks) * BLOCK))
    return max(headers)[1]


def disk_boot(label, image, *, errors=None):
    """Boot a new QEMU process with the data disk, optionally through
    blkdebug, which fails the writes its configuration names."""
    if errors is None:
        vm = Machine(log=TARGET / f"disk-{label}.log", REALOS_DISK=str(image))
    else:
        config = image.parent / f"disk-{label}.conf"
        config.write_text("".join(
            f'[inject-error]\nevent = "pwritev"\nerrno = "5"\n{extra}\n' for extra in errors))
        drive = f"file=blkdebug:{config}:{image},if=none,id=data,format=raw"
        vm = Machine(log=TARGET / f"disk-{label}.log",
                     qemu_args=("-drive", drive, "-device", "nvme,serial=realos-data,drive=data"))
    vm.until("ready\n", timeout=30)
    return vm


def disk_power_off(vm, warning):
    offset = len(vm.log())
    vm.command("shutdown", f"Shut down RealOS?  {warning}\n")
    vm.key("y")
    vm.drain()
    attempt = vm.log()[offset:]
    assert vm.process.returncode == 0 and "Shutdown failed" not in attempt, attempt
    assert "[disk] shutdown complete" in attempt, attempt


def read_back(vm, path):
    """A file's exact text as cat prints it."""
    offset = len(vm.log())
    vm.command(f"cat {path}")
    vm.command("echo end", "$ echo end\nend\n")
    shown = vm.log()[offset:]
    return shown[shown.index(f"$ cat {path}\n") + len(path) + 7:shown.index("$ echo end\n")]


def data_disk():
    """The cold-boot test. Each step is a new QEMU process sharing one
    disposable NVMe image. Only that image takes persistent writes."""
    from data_disk import data_image

    with tempfile.TemporaryDirectory(dir=TARGET) as folder:
        root = Path(folder)
        boot = TARGET / "realos.img"
        alias = root / "alias.img"
        alias.symlink_to(boot)
        for bad in (root, alias, root / "bad,name.img"):
            try:
                data_image(bad, boot, create=True)
            except ValueError:
                continue
            raise AssertionError(f"unsafe data disk accepted: {bad}")
        disk = data_image(root / "data.img", boot, create=True)
        cold_boot(disk)
        saved = image_hash(disk)
        data_image(disk, boot, create=True)
        assert image_hash(disk) == saved, "reopening the image changed it"


def cold_boot(disk):
    entry = "Day 1. Wrote this before the power went off.\nSecond line, Clear sky.\n"
    more = "Day 2. Still here after a cold boot.\n"

    vm = disk_boot("empty", disk)
    try:
        assert "Empty data disk found. Type format to keep files on it.\n" in vm.log()
        vm.command("disk", "Contents     Empty. Type format to keep files on it.")
        vm.command("disk", "Data disk    NVMe at ")
        assert "QEMU NVMe Ctrl" in vm.log() and "Capacity     64 MiB    512-byte sectors" in vm.log()
        vm.command("ls", "/    in RAM, lost on reboot")
        vm.command("mkdir early", "Directory created in RAM.")
        vm.command("format", "Format the empty data disk?  Files in RAM will be saved on it.")
        vm.key("n")
        vm.until("Format canceled. Nothing was written.")
        assert disk.read_bytes() == bytes(64 << 20), "canceled format wrote"
        vm.command("format", "Press Y to continue.")
        vm.pixels("disk-format")
        vm.key("y")
        vm.until("Disk formatted. Saves now go to the disk.")
        vm.command("format", "The data disk is already formatted.")
        vm.command("mkdir notes", "Directory created on the disk.")
        vm.command("edit notes/journal.txt", "Editor opened")
        vm.type(entry)
        offset = len(vm.log())
        vm.key("ctrl", "s")
        vm.until(f"Saved {len(entry)} bytes on the disk", offset)
        vm.pixels("disk-saved")
        vm.key("esc")
        vm.until("Editor closed", offset)
        vm.command("ls notes", "$ ls notes\n/notes    on the disk\njournal.txt ")
        disk_power_off(vm, "Files are saved on the disk.")
    finally:
        vm.close()

    vm = disk_boot("second", disk)
    try:
        assert "Data disk ready. 1 file loaded. Saves go to the disk.\n" in vm.log()
        vm.command("ls", "/    on the disk\nearly/\nnotes/\n")
        assert read_back(vm, "notes/journal.txt") == entry
        vm.command("edit notes/journal.txt", "Editor opened")
        for _ in range(entry.count("\n")):
            vm.key("down")
        vm.type(more)
        offset = len(vm.log())
        vm.key("ctrl", "s")
        vm.until(f"Saved {len(entry + more)} bytes on the disk", offset)
        vm.type("Discard this draft")
        vm.key("esc")
        vm.until("Confirm discard", offset)
        vm.key("esc")
        vm.until("Editor closed", offset)
        assert read_back(vm, "notes/journal.txt") == entry + more
        vm.command("rm early", "Removed from the disk.")
        disk_power_off(vm, "Files are saved on the disk.")
    finally:
        vm.close()
    saved = image_hash(disk)

    # Every write fails. The editor keeps the change and says so.
    vm = disk_boot("write-errors", disk, errors=[""])
    try:
        assert read_back(vm, "notes/journal.txt") == entry + more
        vm.command("edit notes/journal.txt", "Editor opened")
        vm.type("Lost")
        offset = len(vm.log())
        vm.key("ctrl", "s")
        vm.until("[disk] save failed: the disk reported an error", offset)
        vm.until("Not saved: the disk reported an error", offset)
        vm.pixels("disk-write-failed")
        vm.key("esc")
        vm.until("Confirm discard", offset)
        vm.key("esc")
        vm.until("Editor closed\nDiscarded unsaved changes to notes/journal.txt.\n", offset)
        assert read_back(vm, "notes/journal.txt") == entry + more, "discarded draft leaked into RAM"
        vm.command("ls", "/    on the disk, last write failed\n")
        vm.command("mkdir later", "Disk write failed: the disk reported an error. The change is in RAM only.\n")
        vm.command("disk", "Last write failed: the disk reported an error. Disk and RAM may differ.")
        disk_power_off(vm, "The last disk write failed. Changes may be lost.")
    finally:
        vm.close()
    assert image_hash(disk) == saved, "a failed save changed the disk"

    # Only the header writes fail, after the new snapshot reached the disk.
    vm = disk_boot("header-errors", disk, errors=['sector = "0"', 'sector = "8"'])
    try:
        vm.command("edit notes/journal.txt", "Editor opened")
        vm.type("Torn")
        offset = len(vm.log())
        vm.key("ctrl", "s")
        vm.until("[disk] save failed", offset)
        vm.key("esc")
        vm.key("esc")
        vm.until("Editor closed", offset)
        disk_power_off(vm, "The last disk write failed. Changes may be lost.")
    finally:
        vm.close()
    assert image_hash(disk) != saved, "the snapshot write never happened"

    vm = disk_boot("after-errors", disk)
    try:
        assert "Data disk ready. 1 file loaded." in vm.log()
        vm.command("ls", "/    on the disk\nnotes/\n")
        assert read_back(vm, "notes/journal.txt") == entry + more
        # The torn save overwrote the older slot. Save again so both slots
        # hold complete snapshots for the damage test below.
        vm.command("edit notes/day3.txt", "Editor opened")
        vm.type("Day 3.")
        offset = len(vm.log())
        vm.key("ctrl", "s")
        vm.until("Saved 6 bytes on the disk", offset)
        vm.key("esc")
        vm.until("Editor closed", offset)
        disk_power_off(vm, "Files are saved on the disk.")
    finally:
        vm.close()
    print("Cold boot passed: formatted, saved, reread exactly in new processes, failed saves kept the last one",
          flush=True)

    # Damage the newest snapshot. The previous save loads instead.
    data = bytearray(disk.read_bytes())
    data[newest_slot(disk) + 6] ^= 1
    disk.write_bytes(data)
    vm = disk_boot("damaged-newest", disk)
    try:
        assert "Data disk ready. 1 file loaded." in vm.log()
        vm.command("ls notes", "/notes    on the disk\njournal.txt ")
        assert read_back(vm, "notes/journal.txt") == entry + more
        vm.command("cat notes/day3.txt", "No such file or directory.")
        vm.command("disk", "Contents     RealOS files, save 5,")
    finally:
        vm.close()
    # Damage the other one too. RealOS refuses to write and the files stay in RAM.
    data = bytearray(disk.read_bytes())
    for start in (2 * BLOCK, (2 + (len(data) // BLOCK - 2) // 2) * BLOCK):
        data[start + 9] ^= 1
    disk.write_bytes(data)
    refused(disk, "damaged", "The data disk is damaged. RealOS leaves it unchanged. Files stay in RAM.")

    # Data RealOS does not recognize, in the headers or later.
    foreign = disk.parent / "data-foreign.img"
    foreign.write_bytes(os.urandom(4 << 20))
    refused(foreign, "foreign", "The data disk holds other data. RealOS leaves it unchanged. Files stay in RAM.")
    late = disk.parent / "data-late.img"
    late.write_bytes(bytes(3 << 20) + b"keep" + bytes((1 << 20) - 4))
    before = image_hash(late)
    vm = disk_boot("late-data", late)
    try:
        assert "Empty data disk found." in vm.log()
        vm.command("format", "Press Y to continue.")
        vm.key("y")
        vm.until("Format failed: the disk holds other data.")
        vm.command("disk", "Contents     Empty. Type format to keep files on it.")
    finally:
        vm.close()
    assert image_hash(late) == before, "format changed a disk with data"
    small = disk.parent / "data-small.img"
    small.write_bytes(bytes(512 << 10))
    refused(small, "small", "The data disk is smaller than 1 MiB. RealOS leaves it unchanged. Files stay in RAM.")
    # Even an otherwise suitable QEMU device must opt in to data writes.
    drive = f"file={foreign},if=none,id=other,format=raw"
    before = image_hash(foreign)
    vm = Machine(log=TARGET / "disk-other.log", qemu_args=(
        "-drive", drive, "-device", "nvme,serial=other,drive=other"))
    try:
        vm.until("ready\n", timeout=30)
        vm.command("disk", "No data disk. Files stay in RAM.\nDrive        NVMe at ")
        vm.command("format", "No data disk. Files stay in RAM.")
    finally:
        vm.close()
    assert image_hash(foreign) == before
    print("Damaged snapshots fall back, and damaged, foreign, partly used and small disks stay unchanged",
          flush=True)


GPT_LAYOUT = """label: gpt

size=16MiB,type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B,name=EFI
size=32MiB,type=0FC63DAF-8483-4772-8E79-3D69D8477DE4,name=root
type=0657FD6D-A4AB-43C4-84E5-0933C84B4F4F,name="swap space"
"""
# The same table at either sector size, as RealOS lists it.
GPT_LIST = """Partitions   GPT    3 of 128 entries used
  #  Start      Size       Type                Name
  1  1 MiB      16 MiB     EFI system          EFI
  2  17 MiB     32 MiB     Linux filesystem    root
  3  49 MiB     14 MiB     Linux swap          swap space
"""


def drives():
    """Read-only drives beside the data disk. Each drive image must be
    byte-for-byte unchanged, even where QEMU would allow writes."""
    from data_disk import data_image, drive_image

    with tempfile.TemporaryDirectory(dir=TARGET) as folder:
        root = Path(folder)
        images = {}
        for name, sector in (("gpt", 512), ("gpt4k", 4096), ("backup", 512), ("blank", 512)):
            image = root / f"{name}.img"
            with image.open("xb") as out:
                out.truncate(64 << 20)
            if name != "blank":
                subprocess.run(["sfdisk", "-q", "--no-reread", "--no-tell-kernel",
                                "--sector-size", str(sector), image],
                               input=GPT_LAYOUT, text=True, check=True)
            images[name] = (image, sector)
        # Damage the primary header's reserved field. Only the backup is intact.
        data = bytearray(images["backup"][0].read_bytes())
        data[512 + 20] ^= 1
        images["backup"][0].write_bytes(data)
        hashes = {name: image_hash(image) for name, (image, _) in images.items()}
        disk = data_image(root / "data.img", TARGET / "realos.img", create=True)
        for bad in (root, disk, root / "bad,name.img"):
            try:
                drive_image(bad, disk)
            except ValueError:
                continue
            raise AssertionError(f"unsafe drive accepted: {bad}")

        # The launcher attaches the first drive with QEMU refusing writes.
        # OVMF restores a damaged primary GPT from its backup at boot, as
        # UEFI 2.11 section 5.3.2 directs, so the damaged drive is read-only
        # too. QEMU lets the others be written, so only RealOS keeps them
        # intact. The data disk comes last on the bus, so its serial must
        # pick it.
        args = []
        for name, (image, sector) in list(images.items())[1:]:
            locked = ",readonly=on" if name == "backup" else ""
            args += ["-drive", f"file={image},if=none,id={name},format=raw{locked}",
                     "-device", f"nvme,serial=drive-{name},drive={name},"
                     f"logical_block_size={sector},physical_block_size={sector}"]
        args += ["-drive", f"file={disk},if=none,id=data,format=raw",
                 "-device", "nvme,serial=realos-data,drive=data"]
        vm = Machine(log=TARGET / "drives.log", qemu_args=tuple(args),
                     REALOS_DRIVE=str(images["gpt"][0]))
        try:
            vm.until("ready\n", timeout=30)
            assert "Empty data disk found." in vm.log() and "unavailable" not in vm.log(), vm.log()
            vm.command("format", "Press Y to continue.")
            vm.key("y")
            vm.until("Disk formatted. Saves now go to the disk.")
            vm.command("mkdir kept", "Directory created on the disk.")
            offset = len(vm.log())
            vm.command("disk")
            vm.command("echo end", "$ echo end\nend\n")
            shown = vm.log()[offset:]
            vm.pixels("drives")
            first, rest = GPT_LIST.split("\n", 1)
            damaged = f"{first}\n             Primary table: GPT header checksum mismatch. Listed from the backup.\n{rest}"
            for sector, listing in ((512, GPT_LIST), (4096, GPT_LIST), (512, damaged)):
                assert f"read-only\nCapacity     64 MiB    {sector}-byte sectors\n{listing}" in shown, shown
            assert "Partitions   None. The drive has no partition table.\n" in shown, shown
            assert shown.count("Drive        NVMe at ") == 4, shown
            assert "Contents     RealOS files, save " in shown, shown
            disk_power_off(vm, "Files are saved on the disk.")
        finally:
            vm.close()
        for name, (image, _) in images.items():
            assert image_hash(image) == hashes[name], f"RealOS changed the {name} drive"
    print("Read-only drives passed: GPT at 512 and 4096 bytes, backup fallback, blank, all unchanged",
          flush=True)


def refused(image, label, banner):
    before = image_hash(image)
    vm = disk_boot(label, image)
    try:
        assert banner + "\n" in vm.log(), vm.log()
        vm.command("format", "RealOS formats only an empty data disk.")
        vm.command("mkdir notes", "Directory created in RAM.")
        vm.command("ls", "/    in RAM, lost on reboot")
        disk_power_off(vm, "No files in RAM.")
    finally:
        vm.close()
    assert image_hash(image) == before, f"{label} disk changed"


if __name__ == "__main__":
    machine = Machine()
    try:
        test(machine)
    finally:
        machine.close()
    clock()
    pit_clock()
    no_pit()
    tsc_deadline()
    processors(2, "2")
    processors(8, "8")
    processors(4, "xapic", qemu_args=("-cpu", "max,-x2apic"))
    if os.access("/dev/kvm", os.R_OK | os.W_OK):
        processors(8, "kvm", accel="kvm")
    else:
        print("KVM multiprocessor run skipped: no usable /dev/kvm", flush=True)
    restart()
    for model in ("q35", "pc"):
        for legacy in (False, True):
            power_off(model, legacy)
    data_disk()
    drives()
