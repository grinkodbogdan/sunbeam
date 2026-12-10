#!/usr/bin/env python3
"""Boots the kernel in QEMU at a given RAM size and drives the shell.

Checks: boot to prompt, memory accounting, boot budget (BOOT-5),
task spawn/sleep/exit/reap, exception round trip, heap growth and
out-of-memory handling, clean shutdown, and the panic path.
"""
import argparse
import os
import re
import select
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
KERNEL = os.path.join(ROOT, "build", "x86_64", "oxide.mb")
PROMPT = "oxide> "


class Vm:
    def __init__(self, mem):
        self.p = subprocess.Popen(
            ["qemu-system-x86_64", "-m", mem, "-display", "none", "-serial", "stdio",
             "-no-reboot", "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04",
             "-kernel", KERNEL, "-append", "qemu_exit"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.buf = ""
        self.log = ""

    def read_until(self, pattern, timeout=10):
        deadline = time.time() + timeout
        while True:
            m = re.search(pattern, self.buf)
            if m:
                out = self.buf[:m.end()]
                self.buf = self.buf[m.end():]
                return out
            left = deadline - time.time()
            if left <= 0 or self.p.poll() is not None:
                raise TimeoutError(f"waiting for {pattern!r}; got:\n{self.buf[-2000:]}")
            r, _, _ = select.select([self.p.stdout], [], [], left)
            if r:
                chunk = os.read(self.p.stdout.fileno(), 4096).decode(errors="replace").replace("\r", "")
                self.buf += chunk
                self.log += chunk

    def cmd(self, line, timeout=10):
        for ch in line + "\r":
            self.p.stdin.write(ch.encode())
            self.p.stdin.flush()
            time.sleep(0.002)
        out = self.read_until(re.escape(PROMPT), timeout)
        return out[len(line):-len(PROMPT)].strip("\n")

    def wait_exit(self, timeout=10):
        try:
            code = self.p.wait(timeout)
        except subprocess.TimeoutExpired:
            self.p.kill()
            return None
        rest = self.p.stdout.read().decode(errors="replace").replace("\r", "")
        self.buf += rest
        self.log += rest
        return code


passed = 0
def check(cond, what, detail=""):
    global passed
    if not cond:
        print(f"FAIL: {what}\n{detail}")
        sys.exit(1)
    passed += 1
    print(f"  ok  {what}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--mem", default="8M")
    a = ap.parse_args()
    print(f"Booting {KERNEL} with -m {a.mem}")

    vm = Vm(a.mem)
    vm.read_until(re.escape(PROMPT), 15)
    check(True, "boots to the shell prompt")

    out = vm.cmd("mem")
    managed = int(re.search(r"RAM managed by OXF: (\d+) KiB", out).group(1))
    in_use = int(re.search(r"In use: (\d+) KiB", out).group(1))
    check(managed <= 8192, f"runs in {a.mem}: OXF manages {managed} KiB", out)
    check(in_use < 512, f"kernel footprint after boot: {in_use} KiB", out)

    out = vm.cmd("boot")
    total_ms = float(re.search(r"Kernel entry to shell: ([\d.]+) ms", out).group(1))
    check(total_ms <= 500, f"boot budget: kernel entry to shell {total_ms} ms (<= 500)", out)

    vm.cmd("spawn 3")
    vm.read_until(r"\[worker 2\] done", 10)
    check(True, "3 tasks ran, slept and exited")
    time.sleep(0.2)
    vm.cmd("echo reap")  # a reschedule reaps dead tasks
    out = vm.cmd("ps")
    check("worker" not in out, "dead tasks reaped (stacks freed)", out)
    out = vm.cmd("mem")
    stacks = int(re.search(r"task stacks\s+(\d+) KiB", out).group(1))
    check(stacks == 16, f"only the shell stack remains ({stacks} KiB)", out)

    vm.cmd("hog 1500")
    out = vm.cmd("echo alive")
    check("alive" in out and "[hog] done" not in vm.buf + out,
          "shell answers while a never-yielding task runs (preemption)", out)
    vm.read_until(r"\[hog\] done", 10)
    check(True, "busy task finished after its time slice share")

    out = vm.cmd("int3")
    check("breakpoint at rip=" in out and "back from breakpoint" in out, "exception taken and resumed", out)

    out = vm.cmd("alloc 2048")
    check("pattern ok" in out, "2 MiB heap allocation, grows and frees", out)
    out = vm.cmd("alloc 65536")
    check("failed (out of memory)" in out, "64 MiB request fails cleanly, kernel survives", out)
    out = vm.cmd("uptime")
    check(out.startswith("up "), "still responsive after OOM", out)

    vm.p.stdin.write(b"halt\r")
    vm.p.stdin.flush()
    code = vm.wait_exit()
    check(code == 33, f"clean shutdown (qemu exit {code})")

    vm = Vm(a.mem)
    vm.read_until(re.escape(PROMPT), 15)
    vm.p.stdin.write(b"panic\r")
    vm.p.stdin.flush()
    code = vm.wait_exit()
    check(code == 35 and "KERNEL PANIC: panicked at" in vm.buf + vm.log and "in task 'shell'" in vm.buf + vm.log,
          f"panic path reports and stops (qemu exit {code})", vm.buf)

    print(f"All {passed} checks passed at -m {a.mem}")


if __name__ == "__main__":
    main()
