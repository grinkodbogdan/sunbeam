#!/usr/bin/env python3
"""One-command porting, end to end: tools/port.py probes QEMU's PC through
Sunbeam, finds the watchdog's driver in the driver host's Linux and the
accelerator's (QEMU's edu device) only in an Android vendor tree, carries
that driver in (and leaves out an old vendor driver that no longer builds), builds the driver host and the initramfs. This test boots
the result: both drivers must bind to their devices through VFIO, and the
vendor driver must talk to its hardware.

    port_test.py   (make test-port runs port.py first)
"""

import os
import re
import select
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PROMPT = re.compile(r"sunbeam:[^#\n]*# ")
INITRD = os.path.join(ROOT, "build", "port", "pc", "initramfs.cpio")
ARGV = ["qemu-system-x86_64", "-m", "160M", "-display", "none", "-serial", "stdio", "-no-reboot", "-nic", "none",
        "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04", "-device", "edu,addr=0x5", "-device", "i6300esb,addr=0x6", "-device", "pci-testdev,addr=0x7",
        "-kernel", os.path.join(ROOT, "build/x86_64/sunbeam.bin"), "-initrd", INITRD,
        "-append", "qemu_exit vfio=0000:00:06.0,0000:00:05.0,0000:00:07.0"]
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
            return True
    return False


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
    raise TimeoutError(f"waiting for {regex.pattern}; tail:\n{log[-3000:]}")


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


print("[port] " + " ".join(ARGV))
p = subprocess.Popen(ARGV, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
wait_for(PROMPT, 30)
summary = open(os.path.join(ROOT, "build", "port", "pc", "PORT.txt")).read()
check("CONFIG_I6300ESB_WDT (Linux 6.12, unchanged)" in summary and "CONFIG_VENDOR_EDU_ACCEL from vendor" in summary
      and "carried in, builds" in summary, "port.py: watchdog from Linux, accelerator carried in from the vendor tree", summary)
check("CONFIG_VENDOR_LEGACY_TESTDEV from vendor" in summary and "needs hand porting" in summary
      and "pci_set_dma_mask" in summary, "a vendor driver that does not build against 6.12 is left out, with its errors", summary)
t = time.time()
out = sh("linuxdrv 0000:00:05.0", 120)
check('bound to Linux driver "edu_accel"' in out, f"the vendor driver binds in the driver host ({time.time() - t:.1f} s)", out)
check(re.search(r"edu_accel: version 1\.0, liveness ok, 10! = 3628800", out) is not None,
      "the vendor driver drives its hardware (ID, liveness, factorial unit)", out)
out = sh("linuxdrv 0000:00:06.0", 120)
check('bound to Linux driver "i6300ESB timer"' in out and "keepalive ok" in out, "the host kernel's watchdog driver, same build", out)
out = sh("linuxdrv 0000:00:07.0 | grep linuxdrv:", 120)
check("[0x1b36:0x0005] has no Linux driver in this build" in out, "its device is reported as without a driver", out)
p.stdin.write(b"exit 3\r")
p.stdin.flush()
p.wait(20)
check(p.returncode == 33, f"clean power-off (qemu exit {p.returncode})")
check("KERNEL PANIC" not in log, "no kernel panic", log[-2000:])
print(f"[port] all {passed} checks passed")
