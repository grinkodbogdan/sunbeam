#!/usr/bin/env python3
"""Android on Sunbeam: Binder (Android's IPC, a native service in the
Linux personality) and Android apps run straight from their APKs with
droid (from flare), in the same 8 MB machine as the Linux test.

    android_test.py [--arch x86_64|aarch64|riscv64]
    (needs tools/build-android.sh ARCH; make android does both)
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
ap.add_argument("--arch", default="x86_64", choices=["x86_64", "aarch64", "riscv64"])
ARCH = ap.parse_args().arch
INITRD = os.path.join(ROOT, "build", ARCH, "initramfs-android.cpio")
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


print(f"[android {ARCH}] " + " ".join(ARGV))
p = subprocess.Popen(ARGV, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
wait_for(PROMPT, 30)
out = sh("ls /dev/binder /dev/hwbinder /dev/vndbinder; binder-test")
check("/dev/hwbinder" in out and "/dev/vndbinder" in out, "binder devices: /dev/binder, /dev/hwbinder, /dev/vndbinder", out)
check("binder: ok" in out, "Binder: context manager, transactions, handles, fd passing, death notification", out)

expect = {
    "hello": ["droid: org.flare.hello: launching org.flare.hello.MainActivity",
              "I/FlareHello: onCreate on Sunbeam virt-phone, API 35",
              "I/FlareHello: sum 1..100 = 5050, fib(20) = 6765, 7/2.0 = 3.5",
              "I/FlareHello: shapes rect,circle total area 15.142",
              "I/FlareHello: caught IndexOutOfBoundsException",
              "I/FlareHello: onResume: app is running",
              "finished cleanly (0 missing APIs)"],
    "kotlin": ["I/FlareKotlin: Kotlin onCreate on Sunbeam (API 35)",
               "I/FlareKotlin: data class: Task(id=1, title=boot kernel, done=true), copy: Task(id=1, title=boot kernel, done=false), equal: true",
               "I/FlareKotlin: groupingBy: {a=3, b=2, c=1}",
               "I/FlareKotlin: range map: [1, 4, 9, 16, 25], sum 55, max 25",
               "finished cleanly (0 missing APIs)"],
    "selftest": ["I/SelfTest: selftest: 51/51 passed", "finished cleanly (0 missing APIs)"],
}
labels = {"hello": "Java app (lifecycle, collections, exceptions, lambdas)",
          "kotlin": "Kotlin app (R8-shrunk; data/sealed classes, collection operators)",
          "selftest": "self-test app: 51 checks of the DEX interpreter and core library"}
for app, lines in expect.items():
    t = time.time()
    out = sh(f"droid /data/app/{app}.apk; echo status=$?", 120)
    missing = [l for l in lines if l not in out]
    check(not missing and "status=0" in out and "droid: missing" not in out,
          f"{labels[app]} runs from its APK ({time.time() - t:.1f} s)", out + "\nmissing: " + repr(missing))
p.stdin.write(b"exit 3\r")
p.stdin.flush()
p.wait(20)
check(p.returncode == EXIT_OK, f"clean power-off (qemu exit {p.returncode})")
check("KERNEL PANIC" not in log, "no kernel panic", log[-2000:])
print(f"[android {ARCH}] all {passed} checks passed")
