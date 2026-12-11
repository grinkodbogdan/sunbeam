#!/usr/bin/env python3
"""Linux's own drivers on the board's device-tree devices: the ARM64
driver host (linuxdrv --dt) on QEMU's virt machine booted with hw=1. Linux
gets the device tree from Sunbeam and binds its drivers to the board's
devices: the PL061 GPIO controller, gpio-keys on it, the PL031 RTC. Their
registers and interrupts come through /dev/sunbeam-hw. Pressing the power
key (QEMU's system_powerdown) must arrive as a Linux key event.

    dthost_test.py   (needs build/aarch64/initramfs-drivers.cpio with the
                      ARM64 driver host: make dthost)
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
INITRD = os.path.join(ROOT, "build", "aarch64", "initramfs-drivers.cpio")
SOCK = os.path.join(ROOT, "build", "aarch64", "dtmon.sock")
ADDR = 0x40300000
if os.path.exists(SOCK):
    os.remove(SOCK)
ARGV = ["qemu-system-aarch64", "-machine", "virt,gic-version=3", "-cpu", "cortex-a53", "-m", "160M", "-display", "none",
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


print("[dthost] " + " ".join(ARGV))
p = subprocess.Popen(ARGV, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
wait_for(PROMPT, 30)
t = time.time()
send("linuxdrv --dt -t 12\r")
before = wait_for(re.compile(r"linuxdrv: watching input for 12 s\n"), 120)
took = time.time() - t
mon = socket.socket(socket.AF_UNIX)
mon.connect(SOCK)
time.sleep(0.3)
mon.recv(65536)
time.sleep(1)
mon.send(b"system_powerdown\n")
out = before + wait_for(PROMPT, 60)
check("device tree from Sunbeam" in out, "the driver host gets the board's device tree from Sunbeam", out)
check("hostirq" in out and "interrupts forwarded by the host" in out, "Linux takes the board's GIC node as the host interrupt controller", out)
check(re.search(r"amba 9030000.pl061: bound to \"pl061_gpio\"", out) is not None, "Linux's PL061 GPIO driver binds to the board's GPIO block", out)
check(re.search(r"platform gpio-keys: bound to \"gpio-keys\"", out) is not None, "gpio-keys binds to the power key on that GPIO", out)
check(re.search(r"amba 9010000.pl031: bound to \"rtc-pl031\"", out) is not None, "Linux's PL031 RTC driver binds", out)
check(re.search(r"input event\d: gpio-keys", out) is not None, "the key appears as a Linux input device", out)
check("linuxdrv: key 116 down" in out, f"pressing power arrives as KEY_POWER through GPIO and its forwarded interrupt (start {took:.1f} s)", out)
check("Linux stopped" in out, "driver host stops cleanly (claims released)", out)
send("exit 3\r")
p.wait(20)
check(p.returncode == 0, f"clean power-off (qemu exit {p.returncode})")
check("KERNEL PANIC" not in log, "no kernel panic", log[-2000:])
print(f"[dthost] all {passed} checks passed")
