#!/usr/bin/env python3
"""Windows on Sunbeam: a Win32 console program (PE32+, built with
MinGW-w64) started from the shell runs on the NT personality with
Sunbeam's ntdll and kernel32, in the same 8 MB machine.

    windows_test.py   (x86_64; needs tools/build-windows.sh, make windows)
"""
import argparse
import os
import re
import select
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PROMPT = re.compile(r"sunbeam:[^#\n]*# ")
ap = argparse.ArgumentParser()
ap.add_argument("--arch", default="x86_64", choices=["x86_64"])
ARCH = ap.parse_args().arch
INITRD = os.path.join(ROOT, "build", ARCH, "initramfs-windows.cpio")
COMMON = ["-m", "8M", "-display", "none", "-serial", "stdio", "-no-reboot"]
if ARCH == "x86_64":
    ARGV = ["qemu-system-x86_64", *COMMON, "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04",
            "-kernel", os.path.join(ROOT, "build/x86_64/sunbeam.bin"), "-initrd", INITRD, "-append", "qemu_exit"]
    EXIT_OK = 33
else:
    ADDR, MACHINE = {
        "aarch64": (0x40300000, ["qemu-system-aarch64", "-machine", "virt,gic-version=3", "-cpu", "cortex-a53"]),
        "riscv64": (0x80280000, ["qemu-system-riscv64", "-machine", "virt", "-bios", "default"]),
    }[ARCH]
    ARGV = [*MACHINE, *COMMON, "-kernel", os.path.join(ROOT, "build", ARCH, "sunbeam"),
            "-device", f"loader,file={INITRD},addr={ADDR:#x},force-raw=on",
            "-append", f"qemu_exit initrd={ADDR:#x},{os.path.getsize(INITRD)}"]
    EXIT_OK = 0
log = ""
pos = 0
passed = 0


def pump(timeout):
    global log
    r, _, _ = select.select([p.stdout], [], [], timeout)
    if r:
        chunk = os.read(p.stdout.fileno(), 65536)
        if chunk:
            log += chunk.decode(errors="replace").replace("\r", "").replace("\x1b[6n", "")


def wait_for(regex, timeout):
    global pos
    end = time.time() + timeout
    while time.time() < end:
        m = regex.search(log, pos)
        if m:
            out = log[pos:m.start()]
            pos = m.end()
            return out
        pump(0.2)
    raise TimeoutError(f"waiting for {regex.pattern}; tail:\n{log[-2000:]}")


def sh(cmd, timeout=60):
    for ch in cmd + "\r":
        p.stdin.write(ch.encode())
        p.stdin.flush()
        time.sleep(0.002)
    out = wait_for(PROMPT, timeout)
    return out.split("\n", 1)[1] if "\n" in out else ""


def check(cond, what, out=""):
    global passed
    if not cond:
        print(f"FAIL: {what}\n--- output ---\n{out}")
        p.kill()
        sys.exit(1)
    passed += 1
    print(f"  ok  {what}")


print(f"[windows {ARCH}] " + " ".join(ARGV))
p = subprocess.Popen(ARGV, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
wait_for(PROMPT, 30)
out = sh("ls /windows/system32")
check("ntdll.dll" in out and "kernel32.dll" in out, "C:\\Windows\\System32: ntdll.dll, kernel32.dll", out)
t = time.time()
out = sh("winhello.exe one 'two words'; echo status=$?", 60)
check("hello from a Windows program on Sunbeam" in out, f"PE program loads with its DLLs and writes to the console ({time.time() - t:.1f} s)", out)
check('command line: winhello.exe one "two words"' in out, "GetCommandLineA", out)
for line in ["process, module and ids", "heap: 100 KB zeroed", "VirtualAlloc 1 MB and free",
             "4 threads waiting on an event (wait times out)", "WaitForMultipleObjects: all threads done",
             "mutex: 4 threads x 1000 increments", "Sleep(100) and GetTickCount64",
             "CreateFile, WriteFile, ReadFile on C:\\tmp", "missing path: ERROR_PATH_NOT_FOUND"]:
    check("win: ok   " + line in out, line, out)
check("status=7" in out, "ExitProcess(7) is the exit status", out)
out = sh("cat /tmp/win.txt")
check("written by win32" in out, "the file written by the Windows program is in the Linux VFS", out)
out = sh("winhello.exe > /tmp/out.txt; grep -c ok /tmp/out.txt")
check(out.strip().startswith("9"), "standard handles follow shell redirection", out)
out = sh("wincrash.exe; echo status=$?")
check("crashing" in out and "status=5" in out, "an access violation ends the process with STATUS_ACCESS_VIOLATION", out)
out = sh("grep MemAvailable /proc/meminfo")
print("  " + out.strip())
p.stdin.write(b"exit 3\r")
p.stdin.flush()
p.wait(20)
check(p.returncode == EXIT_OK, f"clean power-off (qemu exit {p.returncode})")
check("KERNEL PANIC" not in log, "no kernel panic", log[-2000:])
print(f"[windows {ARCH}] all {passed} checks passed")
