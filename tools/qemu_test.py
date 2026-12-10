#!/usr/bin/env python3
"""Boots an Sunbeam kernel in QEMU and drives its shell.

    qemu_test.py --arch x86_64|riscv64|aarch64|cortex-m|riscv32|esp32s3 [--interactive]

esp32s3 runs on Espressif's QEMU fork (tools/get-xtensa-tools.sh), which
models the real SoC; -kernel loads the RAM-only image and skips the ROM.

Checks: boot to prompt, RAM footprint, boot budget (BOOT-5), task
spawn/sleep/exit/reap, preemption of a task that never yields, a resumable
debug exception, heap growth and clean out-of-memory, shutdown and panic.
"""
import argparse
import os
import re
import select
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PROMPT = "sunbeam> "

def img(arch, name="sunbeam"):
    return os.path.join(ROOT, "build", arch, name)

# micro: Sunbeam-M profile. kib_limit: max RAM in use after boot.
ARCHES = {
    "x86_64": dict(mem="8M", micro=False, kib_limit=512, big=2048, exit_ok={33}, exit_panic={35},
                   cmd=lambda m: ["qemu-system-x86_64", "-m", m, "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04",
                                  "-kernel", img("x86_64", "sunbeam.bin"), "-append", "qemu_exit"]),
    "riscv64": dict(mem="8M", micro=False, kib_limit=512, big=2048, exit_ok={0}, exit_panic=None,
                    cmd=lambda m: ["qemu-system-riscv64", "-machine", "virt", "-m", m, "-bios", "default",
                                   "-kernel", img("riscv64"), "-append", "qemu_exit"]),
    "aarch64": dict(mem="8M", micro=False, kib_limit=512, big=2048, exit_ok={0}, exit_panic=None,
                    cmd=lambda m: ["qemu-system-aarch64", "-machine", "virt,gic-version=3", "-cpu", "cortex-a53",
                                   "-m", m, "-kernel", img("aarch64"), "-append", "qemu_exit"]),
    "cortex-m": dict(mem=None, micro=True, kib_limit=64, big=256, exit_ok=None, exit_panic=None,
                     cmd=lambda m: ["qemu-system-arm", "-machine", "mps2-an386", "-kernel", img("cortex-m")]),
    "riscv32": dict(mem="4M", micro=True, kib_limit=128, big=256, exit_ok={0}, exit_panic=None,
                    cmd=lambda m: ["qemu-system-riscv32", "-machine", "virt", "-m", m, "-bios", "none",
                                   "-kernel", img("riscv32"), "-append", "qemu_exit"]),
    # The image lives in SRAM (code included), hence the higher RAM limit.
    "esp32s3": dict(mem=None, micro=True, kib_limit=96, big=128, exit_ok=None, exit_panic=None,
                    cmd=lambda m: [os.path.join(ROOT, "build", "deps", "qemu-esp", "bin", "qemu-system-xtensa"),
                                   "-machine", "esp32s3", "-kernel", img("esp32s3")]),
}
COMMON = ["-display", "none", "-serial", "stdio", "-no-reboot"]


class Vm:
    def __init__(self, argv):
        self.p = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.buf = ""
        self.log = ""

    def _pump(self, timeout):
        r, _, _ = select.select([self.p.stdout], [], [], timeout)
        if r:
            chunk = os.read(self.p.stdout.fileno(), 4096).decode(errors="replace").replace("\r", "")
            self.buf += chunk
            self.log += chunk
            return bool(chunk)
        return False

    def read_until(self, pattern, timeout=15):
        deadline = time.time() + timeout
        while True:
            m = re.search(pattern, self.buf)
            if m:
                out = self.buf[:m.end()]
                self.buf = self.buf[m.end():]
                return out
            left = deadline - time.time()
            if left <= 0 or (self.p.poll() is not None and not self._pump(0)):
                raise TimeoutError(f"waiting for {pattern!r}; got:\n{self.buf[-2000:]}")
            self._pump(left)

    def send(self, line):
        for ch in line + "\r":
            self.p.stdin.write(ch.encode())
            self.p.stdin.flush()
            time.sleep(0.003)

    def cmd(self, line, timeout=15):
        self.send(line)
        out = self.read_until(re.escape(PROMPT), timeout)
        return out[len(line):-len(PROMPT)].strip("\n")

    def finish(self, timeout=5):
        """Waits for QEMU to exit; kills it if the guest only halts."""
        deadline = time.time() + timeout
        while self.p.poll() is None and time.time() < deadline:
            self._pump(0.1)
        code = self.p.poll()
        if code is None:
            self.p.kill()
            self.p.wait()
        while self._pump(0):
            pass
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
    ap.add_argument("--arch", default="x86_64", choices=ARCHES)
    ap.add_argument("--mem")
    ap.add_argument("--interactive", action="store_true")
    a = ap.parse_args()
    cfg = ARCHES[a.arch]
    mem = a.mem or cfg["mem"]
    argv = cfg["cmd"](mem) + COMMON
    if a.interactive:
        os.execvp(argv[0], argv)

    print(f"[{a.arch}] {' '.join(argv)}")
    vm = Vm(argv)
    vm.read_until(re.escape(PROMPT), 30)
    check(True, "boots to the shell prompt")

    out = vm.cmd("mem")
    managed = int(re.search(r"RAM managed by SBF: (\d+) KiB", out).group(1))
    in_use = int(re.search(r"Kernel uses (\d+) KiB", out).group(1))
    if not cfg["micro"]:
        check(managed <= 8192, f"fits the 8 MB target: SBF manages {managed} KiB", out)
    check(in_use <= cfg["kib_limit"], f"kernel RAM after boot: {in_use} KiB (limit {cfg['kib_limit']})", out)

    out = vm.cmd("boot")
    total_ms = float(re.search(r"Kernel entry to shell: ([\d.]+) ms", out).group(1))
    check(total_ms <= 500, f"boot budget: kernel entry to shell {total_ms} ms (<= 500)", out)

    vm.cmd("spawn 3")
    vm.read_until(r"\[worker 2\] done", 15)
    check(True, "3 tasks ran, slept and exited")
    time.sleep(0.2)
    vm.cmd("echo reap")
    out = vm.cmd("ps")
    check("worker" not in out, "dead tasks reaped (stacks freed)", out)
    stack_kib = 4 if cfg["micro"] else 16
    out = vm.cmd("mem")
    stacks = int(re.search(r"task stacks\s+(\d+) KiB", out).group(1))
    check(stacks == stack_kib, f"only the shell stack remains ({stacks} KiB)", out)

    vm.cmd("hog 1500")
    out = vm.cmd("echo alive")
    check("alive" in out and "[hog] done" not in vm.log,
          "shell answers while a never-yielding task runs (preemption)", out)
    vm.read_until(r"\[hog\] done", 15)
    check(True, "busy task finished")

    out = vm.cmd("int3")
    check("resuming" in out and "back from breakpoint" in out, "debug exception taken and resumed", out)

    big = cfg["big"]
    out = vm.cmd(f"alloc {big}")
    check("pattern ok" in out, f"{big} KiB heap allocation grows the heap and frees", out)
    out = vm.cmd("alloc 65536")
    check("failed (out of memory)" in out, "64 MiB request fails cleanly, kernel survives", out)
    out = vm.cmd("uptime")
    check(out.startswith("up "), "still responsive after out-of-memory", out)

    vm.send("halt")
    vm.read_until("halting", 5)
    code = vm.finish()
    if cfg["exit_ok"] is None:
        check(True, "halt parks the core (MCU: no power-off)")
    else:
        check(code in cfg["exit_ok"], f"clean power-off (qemu exit {code})")

    vm = Vm(argv)
    vm.read_until(re.escape(PROMPT), 30)
    vm.send("panic")
    code = vm.finish(3)
    ok = "KERNEL PANIC: panicked at" in vm.log and "in task 'shell'" in vm.log and "system halted" in vm.log
    if cfg["exit_panic"] is not None:
        ok = ok and code in cfg["exit_panic"]
    check(ok, f"panic path reports and stops (qemu exit {code})", vm.log[-800:])

    print(f"[{a.arch}] all {passed} checks passed")


if __name__ == "__main__":
    main()
