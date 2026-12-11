#!/usr/bin/env python3
"""Micro Linux personality test (Sunbeam-M, no MMU): boots the RV32 kernel
built with LINUX=1 (build/<arch>/sunbeam-linux) in 4 MB with the micro
initramfs.

Phase 1: /init (userspace/micro/init.c) runs its own checks and prints
"ok ..." / "FAIL ...". Phase 2, when the initramfs has BusyBox
(tools/build-micro-userland.sh): /init execs the BusyBox shell (hush,
NOMMU, musl), and this script drives it over the serial console.

    micro_linux_test.py [--arch riscv32] [--no-busybox]
"""
import argparse
import os
import re
import select
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ap = argparse.ArgumentParser()
ap.add_argument("--arch", default="riscv32", choices=["riscv32"])
ap.add_argument("--no-busybox", action="store_true", help="phase 1 only, even if BusyBox was built")
args = ap.parse_args()
ARCH = args.arch
BUSYBOX = not args.no_busybox and os.path.exists(os.path.join(ROOT, "build", ARCH, "busybox"))
INITRD = os.path.join(ROOT, "build", ARCH, "initramfs.cpio")
# The kernel occupies the first ~300 KiB; QEMU puts the device tree at 2 MiB.
ADDR = 0x80100000
ARGV = ["qemu-system-riscv32", "-machine", "virt", "-m", "4M", "-bios", "none", "-display", "none",
        "-serial", "stdio", "-no-reboot", "-kernel", os.path.join(ROOT, "build", ARCH, "sunbeam-linux"),
        "-device", f"loader,file={INITRD},addr={ADDR:#x},force-raw=on",
        "-append", f"qemu_exit initrd={ADDR:#x},{os.path.getsize(INITRD)}"]
# hush's default prompt: the working directory, then "# ".
PROMPT = re.compile(r"(?:^|\n)/[^\n#]*# ")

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
        m = regex.search(log, pos)
        if m:
            out = log[pos:m.start()]
            pos = m.end()
            return out
        if time.time() > deadline or p.poll() is not None:
            while pump(0.2):
                pass
            raise TimeoutError(f"waiting for {regex.pattern}")
        pump(0.1)


def send(text):
    for ch in text:
        p.stdin.write(ch.encode())
        p.stdin.flush()
        time.sleep(0.002)


def sh(cmd, timeout=20):
    send(cmd + "\r")
    try:
        out = wait_for(PROMPT, timeout)
    except TimeoutError:
        check(False, f"shell prompt returns after: {cmd}")
    return out.split("\n", 1)[1] if "\n" in out else ""


def check(cond, what, detail=""):
    global passed
    if not cond:
        print(f"FAIL: {what}\n{detail}\n--- log tail ---\n{log[-2500:]}")
        p.kill()
        sys.exit(1)
    passed += 1
    print(f"  ok  {what}")


def used_kib():
    out = sh("free")
    return int(re.search(r"Mem:\s+(\d+)\s+(\d+)", out).group(2)), out


print(f"[micro linux {ARCH}] " + " ".join(ARGV))
try:
    wait_for(re.compile(r"micro init: \d+ failures\n"), 60)
except TimeoutError:
    check(False, "/init finishes its checks")
check("[linux] started /init as pid 1" in log, "unpacks the initramfs and starts /init in U-mode")
m = re.search(r"kernel entry to first user instruction: ([\d.]+) ms", log)
check(m and float(m.group(1)) <= 500, f"boot budget: kernel entry to first user instruction {m.group(1) if m else '?'} ms")
inner = re.findall(r"^(ok  |FAIL) (.*)$", log, re.M)
for status, what in inner:
    check(status == "ok  ", f"[init] {what}")
check(len(inner) == 17, f"all of init's checks reported ({len(inner)})")

if BUSYBOX:
    t0 = time.time()
    try:
        wait_for(PROMPT, 30)
    except TimeoutError:
        check(False, "BusyBox shell prompt")
    check("BusyBox v" in log and "hush - the humble shell" in log,
          f"unmodified BusyBox (NOMMU, musl) hush is up ({time.time() - t0:.1f} s wall in QEMU)")
    out = sh("echo $((6*7)) $(uname -sm)")
    check(out.strip() == "42 Linux riscv32", "arithmetic; command substitution (hush re-execs itself via /proc/self/exe)", out)
    out = sh("cd /tmp && echo 'line one' > a.txt && echo 'line two' >> a.txt && cat a.txt")
    check("line one\nline two" in out, "redirection: create, append, read back", out)
    out = sh("seq 1 100 | grep 7 | wc -l")
    check(out.strip() == "19", "three-stage pipeline (seq | grep | wc): vfork children map and free memory", out)
    out = sh("mkdir -p d/e && mv a.txt d/e/ && ls d/e && rm -r d && ls; cd /")
    check("a.txt" in out and "d" not in out.split(), "mkdir, mv, ls, rm -r", out)
    out = sh("(echo in a subshell; exit 4); echo status=$?")
    check("in a subshell\nstatus=4" in out, "subshell and its exit status", out)
    out = sh("sleep 1 & echo bg=$!; wait; echo waited")
    check("waited" in out, "background job + wait", out)
    send("sleep 30\r")
    time.sleep(0.5)
    p.stdin.write(b"\x03")
    p.stdin.flush()
    try:
        wait_for(PROMPT, 10)
    except TimeoutError:
        check(False, "Ctrl-C returns to the prompt")
    out = sh("echo status=$?")
    check("status=130" in out, "Ctrl-C interrupts sleep (SIGINT to the foreground group)", out)
    out = sh("hello")
    check("malloc+memset 256 KiB: ok" in out and "exited with 7" in out,
          "musl C program: malloc, posix_spawn (clone on its own stack), waitpid", out)
    out = sh("hello | head -1")
    check(out.strip().startswith("hello from musl on Sunbeam-M"), "pipe into head (early close)", out)
    out = sh("ps; ls -l /proc/self/exe")
    check(re.search(r"^\s+1 .*sh", out, re.M) and "-> /bin/busybox" in out, "ps reads /proc; /proc/self/exe resolves", out)
    out = sh("nosuchcmd")
    check("can't execute 'nosuchcmd'" in out, "missing command reported", out)
    before, _ = used_kib()
    sh("for i in $(seq 1 30); do /bin/true; done", 60)
    after, fout = used_kib()
    check(after - before <= 16, f"no leak over 30 vfork+exec cycles of BusyBox ({before} -> {after} KiB used)", fout)
    check(after <= 2048, f"4 MB machine: {after} KiB used with BusyBox loaded and sh running", fout)
    unimpl = sorted(set(re.findall(r"unimplemented syscall (\d+)", log)))
    check(True, "unimplemented syscalls (informational): " + (", ".join(unimpl) or "none"))
    send("exit 3\r")
    want = "init exited with status 0x300;"
else:
    print("  --  BusyBox not built (tools/build-micro-userland.sh): phase 2 skipped")
    want = "init exited with status 0x0;"

deadline = time.time() + 15
while p.poll() is None and time.time() < deadline:
    pump(0.1)
while pump(0.1):
    pass
check(want in log and p.poll() == 0, f"init's exit status reaches the kernel; clean power-off (qemu exit {p.poll()})")
check("PANIC" not in log and "segmentation fault" not in log.split("micro init:")[-1],
      "no kernel panic; no crash in the shell session")
print(f"[micro linux {ARCH}] all {passed} checks passed")
