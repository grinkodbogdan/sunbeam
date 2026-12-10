#!/usr/bin/env python3
"""Micro Linux personality test (Sunbeam-M, no MMU): boots the RV32 kernel
built with LINUX=1 (build/<arch>/sunbeam-linux) in 4 MB with the micro initramfs. /init (userspace/micro/init.c) runs the
checks itself and prints "ok ..." / "FAIL ..."; this script collects them
and adds the kernel-side ones.

    micro_linux_test.py [--arch riscv32]
"""
import argparse
import os
import re
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ap = argparse.ArgumentParser()
ap.add_argument("--arch", default="riscv32", choices=["riscv32"])
ARCH = ap.parse_args().arch
INITRD = os.path.join(ROOT, "build", ARCH, "initramfs.cpio")
# The kernel occupies the first ~200 KiB; QEMU puts the device tree at 2 MiB.
ADDR = 0x80100000
ARGV = ["qemu-system-riscv32", "-machine", "virt", "-m", "4M", "-bios", "none", "-display", "none",
        "-serial", "stdio", "-no-reboot", "-kernel", os.path.join(ROOT, "build", ARCH, "sunbeam-linux"),
        "-device", f"loader,file={INITRD},addr={ADDR:#x},force-raw=on",
        "-append", f"qemu_exit initrd={ADDR:#x},{os.path.getsize(INITRD)}"]

print(f"[micro linux {ARCH}] " + " ".join(ARGV))
try:
    r = subprocess.run(ARGV, stdin=subprocess.DEVNULL, capture_output=True, timeout=60)
    log, code = r.stdout.decode(errors="replace").replace("\r", ""), r.returncode
except subprocess.TimeoutExpired as e:
    log, code = (e.stdout or b"").decode(errors="replace").replace("\r", ""), None

passed = 0


def check(cond, what):
    global passed
    if not cond:
        print(f"FAIL: {what}\n--- log tail ---\n{log[-2500:]}")
        sys.exit(1)
    passed += 1
    print(f"  ok  {what}")


check("[linux] started /init as pid 1" in log, "unpacks the initramfs and starts /init in U-mode")
m = re.search(r"kernel entry to first user instruction: ([\d.]+) ms", log)
check(m and float(m.group(1)) <= 500, f"boot budget: kernel entry to first user instruction {m.group(1) if m else '?'} ms")
inner = re.findall(r"^(ok  |FAIL) (.*)$", log, re.M)
for status, what in inner:
    check(status == "ok  ", f"[init] {what}")
check(len(inner) == 17,f"all of init's checks reported ({len(inner)})")
check("init exited with status 0x0;" in log and code == 0, f"init exits 0; clean power-off (qemu exit {code})")
check("PANIC" not in log, "no kernel panic")
print(f"[micro linux {ARCH}] all {passed} checks passed")
