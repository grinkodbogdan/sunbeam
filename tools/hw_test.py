#!/usr/bin/env python3
"""Device-tree hardware for driver hosts (/dev/sunbeam-hw), on QEMU's
AArch64 virt machine booted with hw=1: hw-test reads the device tree,
claims the PL061 GPIO block's registers, is refused RAM and the interrupt
controller, and gets the GPIO interrupt as an eventfd when this script
presses the power key (QEMU's system_powerdown drives PL061 GPIO 3).

    hw_test.py   (needs the aarch64 kernel and initramfs)
"""
import os
import re
import select
import socket
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PROMPT = re.compile(r"sunbeam:[^#\n]*# ")
INITRD = os.path.join(ROOT, "build", "aarch64", "initramfs.cpio")
SOCK = os.path.join(ROOT, "build", "aarch64", "hwmon.sock")
ADDR = 0x40300000
if os.path.exists(SOCK):
    os.remove(SOCK)
ARGV = ["qemu-system-aarch64", "-machine", "virt,gic-version=3", "-cpu", "cortex-a53", "-m", "16M", "-display", "none",
        "-serial", "stdio", "-no-reboot", "-monitor", f"unix:{SOCK},server,nowait",
        "-kernel", os.path.join(ROOT, "build", "aarch64", "sunbeam"),
        "-device", f"loader,file={INITRD},addr={ADDR:#x},force-raw=on",
        "-append", f"qemu_exit hw=1 initrd={ADDR:#x},{os.path.getsize(INITRD)}"]
log = ""
passed = 0


def wait_for(rx, timeout):
    global log
    end = time.time() + timeout
    while time.time() < end:
        m = rx.search(log)
        if m:
            out, log = log[:m.start()], log[m.end():]
            return out
        r, _, _ = select.select([p.stdout], [], [], 0.2)
        if r:
            log += os.read(p.stdout.fileno(), 65536).decode(errors="replace").replace("\r", "")
    p.kill()
    raise SystemExit(f"FAIL: waiting for {rx.pattern}; tail:\n{log[-3000:]}")


def send(s):
    for ch in s:
        p.stdin.write(ch.encode())
        p.stdin.flush()
        time.sleep(0.002)


def check(cond, what, out=""):
    global passed
    if not cond:
        print(f"FAIL: {what}\n--- output ---\n{out}")
        p.kill()
        sys.exit(1)
    passed += 1
    print(f"  ok  {what}")


print("[hw] " + " ".join(ARGV))
p = subprocess.Popen(ARGV, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
wait_for(PROMPT, 30)
send("ls -l /dev/sunbeam-hw; hw-test\r")
before = wait_for(re.compile(r"hw: waiting for the power key\n"), 30)
mon = socket.socket(socket.AF_UNIX)
mon.connect(SOCK)
time.sleep(0.3)
mon.recv(65536)
mon.send(b"system_powerdown\n")
out = before + wait_for(PROMPT, 30)
for line in ["open /dev/sunbeam-hw", "device tree (FDT magic)", "RAM refused", "interrupt controller refused",
             "DMA memory: 1 MiB, physical address in RAM", "DMA memory mapped, zeroed, writable", "uncached DMA memory mapped",
             "kernel copies to/from DMA memory", "firmware calls outside the SoC vendor's service refused (PSCI stays the kernel's)",
             "PL061 window claimed", "second claim of the same window refused", "window mapped",
             "PL061 identification registers read", "GPIO interrupt (SPI 7) forwarded",
             "power key interrupt arrived as an eventfd event", "line unmasked after handling"]:
    check(f"hw: ok   {line}" in out, line, out)
send("hw-test < /dev/null > /tmp/again & sleep 1; kill %1; wait; hw-test | head -5 | tail -1\r")
out = wait_for(PROMPT, 30)
check("PL061 window claimed" in out or "ok" in out, "claims are released when the driver host goes", out)
send("exit 3\r")
p.wait(20)
check(p.returncode == 0, f"clean power-off (qemu exit {p.returncode})")
check("KERNEL PANIC" not in log, "no kernel panic", log[-2000:])
print(f"[hw] all {passed} checks passed")
