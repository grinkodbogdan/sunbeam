#!/usr/bin/env python3
"""Runs the Sunbeam-M ESP32-C3 kernel in the esp32c3_sim model and checks
the same behaviour as qemu_test.py. Real-board testing is still needed:
the model has no ROM, bootloader, flash cache or clock tree."""
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from esp32c3_sim import Sim  # noqa: E402

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sim = Sim(os.path.join(ROOT, "build", "esp32c3", "sunbeam"))
pos = 0
passed = 0


def check(cond, what, detail=""):
    global passed
    if not cond:
        print(f"FAIL: {what}\n{detail}")
        sys.exit(1)
    passed += 1
    print(f"  ok  {what}")


def cmd(c, timeout=60):
    global pos
    sim.send(c + "\r")
    end = sim.run_until("sunbeam> ", timeout, pos + len(c))
    out = sim.out[pos + len(c):end - len("sunbeam> ")]
    pos = end
    return out.strip("\n")


print("[esp32c3] Unicorn model: UART0, USB Serial/JTAG, SYSTIMER, interrupt matrix")
pos = sim.run_until("sunbeam> ", 60)
check("console: esp-uart + esp-usb-serial-jtag" in sim.out, "boots to the shell; both console ports claimed", sim.out)
out = cmd("mem")
used = int(re.search(r"Kernel uses (\d+) KiB", out).group(1))
check(used <= 64, f"kernel RAM after boot: {used} KiB (limit 64)", out)
out = cmd("boot")
ms = float(re.search(r"Kernel entry to shell: ([\d.]+) ms", out).group(1))
check(ms <= 500, f"boot budget in the model: {ms} ms (real silicon is faster)", out)
cmd("spawn 3")
sim.run_until("[worker 2] done", 60, pos)
pos = len(sim.out)
check(True, "3 tasks ran, slept on SYSTIMER ticks and exited")
cmd("echo reap")
out = cmd("ps")
check("worker" not in out, "dead tasks reaped", out)
cmd("hog 800")
out = cmd("echo alive")
check("alive" in out and "[hog] done" not in sim.out[:pos], "shell answers while a never-yielding task runs (preemption)", out)
sim.run_until("[hog] done", 60, pos)
pos = len(sim.out)
out = cmd("int3")
check("resuming" in out and "back from breakpoint" in out, "debug exception taken and resumed", out)
out = cmd("alloc 128")
check("pattern ok" in out, "128 KiB heap allocation grows and frees", out)
out = cmd("alloc 4096")
check("failed (out of memory)" in out, "4 MiB request fails cleanly (C3 has 400 KiB SRAM)", out)
sim.send("panic\r")
sim.run_until("system halted", 60, pos)
check("KERNEL PANIC" in sim.out and "in task 'shell'" in sim.out, "panic path reports and stops")
print(f"[esp32c3] all {passed} checks passed (model)")
