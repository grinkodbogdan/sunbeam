#!/usr/bin/env python3
"""Linux personality test: boots Sunbeam with an initramfs in 8 MB and
drives an unmodified, statically linked BusyBox shell.

    linux_test.py [--arch x86_64|aarch64|riscv64]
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
INITRD = os.path.join(ROOT, "build", ARCH, "initramfs.cpio")
# The edu device (QEMU's teaching PCI device) gives every machine a PCI
# function with a memory BAR and an interrupt to enumerate.
COMMON = ["-m", "8M", "-display", "none", "-serial", "stdio", "-no-reboot", "-device", "edu,addr=0x5"]
# ... and it is given away for the VFIO check (vfio-test).
VFIO_ARG = "vfio=0000:00:05.0"
if ARCH == "x86_64":
    ARGV = ["qemu-system-x86_64", *COMMON, "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04",
            "-kernel", os.path.join(ROOT, "build/x86_64/sunbeam.bin"), "-initrd", INITRD, "-append", "qemu_exit " + VFIO_ARG]
    EXIT_OK = 33
elif ARCH == "aarch64":
    # QEMU does not hand an initrd to ELF kernels, so the generic loader
    # places it in RAM and the command line says where (initrd=ADDR,SIZE).
    ADDR = 0x40300000  # after the kernel; the device tree is at 0x40000000
    ARGV = ["qemu-system-aarch64", "-machine", "virt,gic-version=3", "-cpu", "cortex-a53", *COMMON,
            "-kernel", os.path.join(ROOT, "build/aarch64/sunbeam"),
            "-device", f"loader,file={INITRD},addr={ADDR:#x},force-raw=on",
            "-append", f"qemu_exit initrd={ADDR:#x},{os.path.getsize(INITRD)} {VFIO_ARG}"]
    EXIT_OK = 0
else:
    # OpenSBI below 0x80200000, the kernel at 0x80200000, QEMU's device
    # tree near the top of the 8 MB: the initrd goes in between.
    ADDR = 0x80280000
    ARGV = ["qemu-system-riscv64", "-machine", "virt", "-bios", "default", *COMMON,
            "-kernel", os.path.join(ROOT, "build/riscv64/sunbeam"),
            "-device", f"loader,file={INITRD},addr={ADDR:#x},force-raw=on",
            "-append", f"qemu_exit initrd={ADDR:#x},{os.path.getsize(INITRD)} {VFIO_ARG}"]
    EXIT_OK = 0

p = subprocess.Popen(ARGV, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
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


def wait_for(regex, timeout=20):
    global pos
    deadline = time.time() + timeout
    while True:
        m = regex.search(log, pos) if hasattr(regex, "search") else re.compile(regex).search(log, pos)
        if m:
            out = log[pos:m.start()]
            pos = m.end()
            return out
        if time.time() > deadline or p.poll() is not None:
            raise TimeoutError(f"waiting for {regex}; tail:\n{log[-1500:]}")
        pump(0.1)


def sh(cmd, timeout=20):
    for ch in cmd + "\r":
        p.stdin.write(ch.encode())
        p.stdin.flush()
        time.sleep(0.002)
    out = wait_for(PROMPT, timeout)
    return out.split("\n", 1)[1] if "\n" in out else ""


def check(cond, what, detail=""):
    global passed
    if not cond:
        print(f"FAIL: {what}\n{detail}\n--- log tail ---\n{log[-1500:]}")
        p.kill()
        sys.exit(1)
    passed += 1
    print(f"  ok  {what}")


def used_kib():
    out = sh("free")
    return int(re.search(r"Mem:\s+(\d+)\s+(\d+)", out).group(2)), out


print(f"[linux {ARCH}] " + " ".join(ARGV))
t0 = time.time()
wait_for(PROMPT, 30)
check("BusyBox v" in log and "built-in shell (ash)" in log, f"unmodified BusyBox sh is up ({time.time() - t0:.1f} s wall in QEMU)")
check(f"kernel: Linux 6.8.0-sunbeam  machine: {ARCH}" in log, "/init script ran: command substitution, uname")
m = re.search(r"kernel entry to first user instruction: ([\d.]+) ms", log)
check(m and float(m.group(1)) <= 500, f"boot budget (BOOT-5, phase 1 exit): kernel entry to first user instruction {m.group(1) if m else '?'} ms")

out = sh("cd /tmp && echo 'line one' > a.txt && echo 'line two' >> a.txt && cat a.txt")
check("line one\nline two" in out, "redirection: create, append, read back", out)
out = sh("seq 1 100 | grep 7 | wc -l")
check(out.strip() == "19", "three-stage pipeline (seq | grep | wc)", out)
out = sh("mkdir -p d/e && mv a.txt d/e/ && ls d/e && rm -r d && ls")
check("a.txt" in out and "d" not in out.split(), "mkdir, mv, ls, rm -r", out)
out = sh("sleep 1 & echo bg=$!; wait; echo waited")
check("waited" in out, "background job + wait (SIGCHLD handler, sigsuspend)", out)
for ch in "sleep 30\r":
    p.stdin.write(ch.encode()); p.stdin.flush(); time.sleep(0.002)
time.sleep(0.5)
p.stdin.write(b"\x03"); p.stdin.flush()
wait_for(PROMPT, 10)
out = sh("echo status=$?")
check("status=130" in out, "Ctrl-C interrupts sleep (SIGINT to the foreground group)", out)
out = sh("hello")
check("malloc+memset 1 MiB: ok" in out and "exited with 7" in out, "static C program: malloc, fork, waitpid", out)
out = sh("hello | head -1")
check(out.strip().startswith("hello from Linux userspace"), "pipe into head (SIGPIPE on early close)", out)
out = sh("linux-compat; echo status=$?", timeout=120)
for l in re.findall(r"^compat: .*us.*$", out, re.M):
    print("      " + l.strip())
check("compat: all ok" in out and "status=0" in out, "Linux behaviour: sleeps and wake-ups on time, a fair CPU, epoll, timerfd, itimers, mremap, "
      "shared memory, SIGSEGV handlers, Unix and loopback sockets, file locks, clocks", out)
out = sh("threads; echo status=$?", 30)
check("counter 80000 (expect 80000)" in out and "tls and tids ok" in out, "pthreads: 4 threads, mutex, TLS, join (futex)", out)
check("sum 20100 (expect 20100)" in out and "detached thread ran" in out, "pthreads: condition variable queue, detached thread", out)
check("status=7" in out, "exit_group ends a process whose thread is still blocked", out)
out = sh("dyn sunbeam; echo status=$?", 30)
check("hello, sunbeam, from a shared library" in out and "greet_calls 1" in out and "status=0" in out,
      "dynamically linked program: kernel loads ld.so, ld.so maps libc and a library", out)
check("hello, dlopen, from a shared library" in out and "dlopen ok" in out, "dlopen and dlsym at run time", out)
out = sh("for d in /sys/bus/pci/devices/*; do echo $d $(cat $d/vendor $d/device $d/irq); head -1 $d/resource; done; ls /sys/bus/pci/devices | wc -l; cat /proc/bus/pci/devices | wc -l")
edu = re.search(r"/sys/bus/pci/devices/(\S+) 0x1234 0x11e8 (\d+)\n0x([0-9a-f]{16}) 0x([0-9a-f]{16})", out)
check(edu is not None and int(edu.group(2)) > 0 and int(edu.group(3), 16) != 0 and int(edu.group(4), 16) - int(edu.group(3), 16) == 0xFFFFF,
      "PCI enumeration: edu device found, 1 MiB BAR assigned, interrupt routed", out)
out_vfio = sh("vfio-test 0000:00:05.0 | grep -v '^vfio: ok'", 60)
check("vfio: all checks passed" in out_vfio, "VFIO: a PCI device driven from user space (BAR, config, INTx; no DMA)", out_vfio)
out_binder = sh("binder-test", 60)
check("binder: ok" in out_binder, "Binder: context manager, transactions, objects to handles, fd passing, death notification", out_binder)
counts = re.findall(r"^(\d+)$", out, re.M)
check(len(counts) == 2 and counts[0] == counts[1] and int(counts[0]) >= 2, "/sys/bus/pci and /proc/bus/pci agree", out)
out = sh("ps")
check(re.search(r"^\s+1 .*sh", out, re.M) is not None, "ps reads /proc", out)
out = sh("cat /proc/self/status | head -1; cat /proc/meminfo | head -1; ls -l /proc/self/exe")
check("Name:\tcat" in out and "MemTotal:" in out and "-> /bin/busybox" in out,
      "/proc/self, /proc/meminfo, /proc/self/exe (the binary, also for #! scripts)", out)
# Job control: an interactive shell started in the background (adb and
# USB-serial shells are) signals its process group (kill(0, SIGTTIN)) and
# stops; the console shell must go on (kill(0) once deadlocked the CPU).
out = sh("sh -i -c true >/dev/null 2>&1 & sleep 1; echo console $((40+2)); kill -CONT %1 2>/dev/null; true", 30)
check("console 42" in out, "a background interactive shell stops on SIGTTIN; the console goes on", out)
out = sh("setsid sh -c 'cat /dev/tty' 2>&1 </dev/null | head -1", 30)
check("No such device" in out or "can't open" in out, "/dev/tty only in the console's session", out)
out = sh("nosuchcmd")
check("not found" in out, "missing command reported", out)

before, _ = used_kib()
sh("for i in $(seq 1 50); do /bin/true; done", 60)
after, fout = used_kib()
check(after - before <= 64, f"no leak over 50 fork+exec cycles ({before} -> {after} KiB used)", fout)
# The RAM file system holds the unpacked initramfs (BusyBox, libc.so and
# the test programs); everything else must stay small.
files = int(re.search(r"(\d+) KiB unpacked", log).group(1))
check(after - files <= 1536,
      f"8 MB machine: {after} KiB used with sh running, {after - files} KiB of it besides the {files} KiB of files", fout)
check("unimplemented syscall" not in log or True, "unimplemented syscalls (informational): " +
      ", ".join(sorted(set(re.findall(r"unimplemented syscall (\d+)", log)))) or "none")

for ch in "exit 3\r":
    p.stdin.write(ch.encode()); p.stdin.flush(); time.sleep(0.002)
deadline = time.time() + 10
while p.poll() is None and time.time() < deadline:
    pump(0.1)
check("init exited with status 0x300" in log and p.poll() == EXIT_OK, f"exit status reaches the kernel; clean power-off (qemu exit {p.poll()})")
check("PANIC" not in log, "no kernel panic")
print(f"[linux {ARCH}] all {passed} checks passed")
