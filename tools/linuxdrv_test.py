#!/usr/bin/env python3
"""Foreign drivers: Linux's own drivers in the driver host (linuxdrv, LKL)
on Sunbeam, reaching their hardware through /dev/vfio.

QEMU's PC gets an Intel 6300ESB watchdog and the edu device, both given
away with `vfio=`. The test runs the VFIO checks, then the driver host:
Linux's i6300esb driver must bind and drive the watchdog. Then the host is
killed while it owns the device and started again (restart without
reboot, DRV-2).

    linuxdrv_test.py   (needs build/linuxdrv/linuxdrv: make linuxdrv)
"""
import os
import re
import select
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PROMPT = re.compile(r"sunbeam:[^#\n]*# ")
INITRD = os.path.join(ROOT, "build", "x86_64", "initramfs-drivers.cpio")
ARGV = ["qemu-system-x86_64", "-m", "160M", "-display", "none", "-serial", "stdio", "-no-reboot", "-nic", "none",
        "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04", "-device", "edu,addr=0x5", "-device", "i6300esb,addr=0x6",
        "-kernel", os.path.join(ROOT, "build/x86_64/sunbeam.bin"), "-initrd", INITRD,
        "-append", "qemu_exit vfio=0000:00:06.0,0000:00:05.0"]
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


print("[linuxdrv] " + " ".join(ARGV))
p = subprocess.Popen(ARGV, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
wait_for(PROMPT, 30)
out = sh("vfio-test 0000:00:05.0 | tail -1")
check("all checks passed" in out, "VFIO: edu device driven from user space", out)
t = time.time()
out = sh("linuxdrv 0000:00:06.0", 120)
took = time.time() - t
check("bound to Linux driver \"i6300ESB timer\"" in out, f"Linux's i6300esb driver binds in the driver host ({took:.1f} s)", out)
check(re.search(r"watchdog: timeout \d+ s, set to 20 s \(ok\), keepalive ok", out) is not None,
      "the watchdog is driven through Linux's watchdog API", out)
check("Linux stopped" in out, "driver host stops cleanly", out)
out = sh("linuxdrv -t 60 0000:00:06.0 > /tmp/drv.log & sleep 8; kill -9 $!; wait; cat /tmp/drv.log | grep bound", 120)
check("bound to Linux driver" in out, "a driver host killed while owning the device", out)
out = sh("linuxdrv 0000:00:06.0 | grep -E 'bound|keepalive'", 120)
check("bound to Linux driver \"i6300ESB timer\"" in out and "keepalive ok" in out, "restarted without reboot: the device is probed again (DRV-2)", out)
out = sh("vfio-test 0000:00:05.0 | tail -1")
check("all checks passed" in out, "the other device was never disturbed", out)
p.stdin.write(b"exit 3\r")
p.stdin.flush()
p.wait(20)
check(p.returncode == 33, f"clean power-off (qemu exit {p.returncode})")
check("KERNEL PANIC" not in log, "no kernel panic", log[-2000:])
print(f"[linuxdrv] all {passed} checks passed")
