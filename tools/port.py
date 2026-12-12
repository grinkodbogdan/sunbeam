#!/usr/bin/env python3
"""Port a machine's drivers to Sunbeam in one command.

    port.py --name pc --qemu x86_64 --qemu-device edu,addr=0x5 \\
            --tree android=~/android-vendor-kernel --build

1. Hardware: what the machine has. --qemu boots Sunbeam in QEMU (with any
   extra --qemu-device) and reads /proc/bus/pci/devices from its shell,
   plus the device tree QEMU generates on ARM and RISC-V boards. For real
   hardware, give --pci-file (Sunbeam's /proc/bus/pci/devices from the
   board) and/or --dtb.
2. Drivers: tools/port-drivers.py looks for a driver for every device in
   the driver host's own kernel first (Linux 6.12, so whatever it picks is
   built unchanged), then in the --tree kernels in the order given:
   a newer mainline, Android common, a vendor tree.
3. Carry-in: a driver found only in another tree (typically an Android
   vendor driver) is copied with its directory's sources into an overlay
   (drivers/sbport) with a generated Makefile; its Kconfig dependencies go
   into the board's config fragment.
4. --build: builds the driver host with the fragment and the overlay. Each
   carried driver is compiled on its own first; one that does not build
   against 6.12 is left out and its errors are reported (that driver needs
   hand porting). Then packs the initramfs with the driver host.

Output in build/port/NAME: hardware (pci.txt, board.dtb), report.json,
config-board, overlay/, linuxdrv, PORT.txt (the summary).
"""
import argparse
import json
import os
import re
import select
import shutil
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PROMPT = re.compile(r"sunbeam:[^#\n]*# ")


def run(cmd, **kw):
    print("+ " + " ".join(cmd), flush=True)
    return subprocess.run(cmd, check=True, **kw)


# ------------------------------------------------------------ 1. hardware

def qemu_argv(arch, devices, dtb_out=None):
    common = ["-m", "8M", "-display", "none", "-serial", "stdio", "-no-reboot"]
    extra = [x for d in devices for x in ("-device", d)]
    if arch == "x86_64":
        return ["qemu-system-x86_64", *common, "-device", "isa-debug-exit,iobase=0xf4,iosize=0x04", *extra,
                "-kernel", os.path.join(ROOT, "build/x86_64/sunbeam.bin"),
                "-initrd", os.path.join(ROOT, "build/x86_64/initramfs.cpio"), "-append", "qemu_exit"]
    addr, machine = {
        "aarch64": (0x40300000, ["qemu-system-aarch64", "-machine", "virt,gic-version=3", "-cpu", "cortex-a53"]),
        "riscv64": (0x80280000, ["qemu-system-riscv64", "-machine", "virt", "-bios", "default"]),
    }[arch]
    if dtb_out:
        machine[2] += f",dumpdtb={dtb_out}"
    initrd = os.path.join(ROOT, "build", arch, "initramfs.cpio")
    return [*machine, *common, *extra, "-kernel", os.path.join(ROOT, "build", arch, "sunbeam"),
            "-device", f"loader,file={initrd},addr={addr:#x},force-raw=on",
            "-append", f"qemu_exit initrd={addr:#x},{os.path.getsize(initrd)}"]


def probe_qemu(arch, devices, out):
    """Boots Sunbeam with the devices and asks it what it found."""
    if arch != "x86_64":
        run(qemu_argv(arch, devices, os.path.join(out, "board.dtb")), capture_output=True)
    argv = qemu_argv(arch, devices)
    p = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    log = ""

    def until(rx, timeout):
        nonlocal log
        end = time.time() + timeout
        while time.time() < end:
            m = rx.search(log)
            if m:
                text, log = log[:m.start()], log[m.end():]
                return text
            r, _, _ = select.select([p.stdout], [], [], 0.2)
            if r:
                log += os.read(p.stdout.fileno(), 65536).decode(errors="replace").replace("\r", "")
        p.kill()
        raise SystemExit(f"port: Sunbeam did not answer in QEMU; tail:\n{log[-1500:]}")

    until(PROMPT, 60)
    p.stdin.write(b"cat /proc/bus/pci/devices; echo ==end==\r")
    p.stdin.flush()
    text = until(re.compile(r"\n==end==\n"), 30)
    p.stdin.write(b"exit 3\r")
    p.stdin.flush()
    p.wait(20)
    lines = [l for l in text.split("\n") if re.match(r"^[0-9a-f]{4}\t[0-9a-f]{8}\t", l)]
    with open(os.path.join(out, "pci.txt"), "w") as f:
        f.write("\n".join(lines) + "\n")
    print(f"port: Sunbeam on QEMU {arch} reports {len(lines)} PCI devices")


# ------------------------------------------------------------ 3. carry-in

def overlay_for(tree, driver, config, out_dir):
    """Copies a driver's directory (sources and headers) into the overlay
    with a Makefile that builds just this driver. Returns the directory."""
    rel_dir, cfile = os.path.split(driver)
    obj = cfile[:-2]
    name = re.sub(r"[^A-Za-z0-9_]", "_", f"{os.path.basename(os.path.normpath(tree))}_{rel_dir}")
    dst = os.path.join(out_dir, name)
    os.makedirs(dst, exist_ok=True)
    src = os.path.join(tree, rel_dir)
    for fn in os.listdir(src):
        if fn.endswith((".c", ".h")):
            shutil.copy2(os.path.join(src, fn), dst)
    # the object's own lines from the original Makefile (composite objects)
    composite = []
    owner = obj
    for mk in ("Makefile", "Kbuild"):
        p = os.path.join(src, mk)
        if os.path.exists(p):
            text = open(p, errors="replace").read().replace("\\\n", " ")
            # the driver file may be one part of a composite object
            for l in text.splitlines():
                m = re.match(r"\s*([\w-]+)-(?:y|objs|\$\(CONFIG_\w+\))\s*[:+]?=\s*(.*)", l)
                if m and not m.group(1).startswith("obj") and f"{obj}.o" in m.group(2).split():
                    owner = m.group(1)
            for l in text.splitlines():
                if re.match(rf"\s*{re.escape(owner)}-(y|objs|\$\(CONFIG_\w+\))\s*[:+]?=", l):
                    composite.append(re.sub(r"\$\(CONFIG_\w+\)", "y", l.strip()))
    obj = owner
    sym = config[len("CONFIG_"):]
    existing = open(os.path.join(dst, "Makefile")).read() if os.path.exists(os.path.join(dst, "Makefile")) else ""
    with open(os.path.join(dst, "Makefile"), "w") as f:
        if not existing:
            f.write(f"# Carried in from {tree}:{rel_dir} by tools/port.py\n")
            tinc = os.path.abspath(os.path.join(tree, "include"))
            if os.path.isdir(tinc):
                f.write(f"ccflags-y += -idirafter {tinc}\n")
        else:
            f.write(existing)
        f.write(f"ccflags-y += -DCONFIG_{sym}=1\nobj-y += {obj}.o\n")
        for l in composite:
            f.write(l + "\n")
    return name


# ------------------------------------------------------------ main

def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--name", required=True, help="the machine (output in build/port/NAME)")
    ap.add_argument("--qemu", choices=["x86_64", "aarch64", "riscv64"], help="probe a QEMU machine running Sunbeam")
    ap.add_argument("--qemu-device", action="append", default=[], help="extra QEMU -device (repeatable)")
    ap.add_argument("--pci-file", help="/proc/bus/pci/devices from Sunbeam on the board")
    ap.add_argument("--dtb", help="the board's device tree (.dtb or .dts)")
    ap.add_argument("--host-tree", default=os.path.join(ROOT, "build/deps/lkl"), help="the driver host's kernel (LKL)")
    ap.add_argument("--tree", action="append", default=[], help="NAME=PATH, more kernels in order of preference")
    ap.add_argument("--only", help="comma-separated PCI slots (as in pci.txt, e.g. 0028,0030) to port; default all")
    ap.add_argument("--include", help="regex: port only devices whose node, driver or option matches")
    ap.add_argument("--exclude", help="regex: leave out devices whose node, driver or option matches")
    ap.add_argument("--arch", choices=["x86_64", "arm64"], default="x86_64",
                    help="the driver host's CPU (arm64: phones and boards, with the device-tree base config)")
    ap.add_argument("--config-extra", help="file of CONFIG_ lines to add (what the device tree does not name)")
    ap.add_argument("--build", action="store_true", help="build the driver host and the initramfs")
    a = ap.parse_args()

    out = os.path.join(ROOT, "build", "port", a.name)
    os.makedirs(out, exist_ok=True)
    t0 = time.time()

    # 1. hardware
    pci, dtb = a.pci_file, a.dtb
    if a.qemu:
        probe_qemu(a.qemu, a.qemu_device, out)
        pci = os.path.join(out, "pci.txt")
        if a.qemu != "x86_64":
            dtb = os.path.join(out, "board.dtb")
    if not (pci or dtb):
        ap.error("no hardware: give --qemu, --pci-file or --dtb")
    if a.only and pci:
        keep = set(a.only.split(","))
        sel = os.path.join(out, "pci-selected.txt")
        with open(pci) as f, open(sel, "w") as g:
            g.writelines(l for l in f if l.split("\t")[0] in keep)
        pci = sel

    # 2. drivers
    host = os.path.realpath(a.host_tree)
    cmd = [sys.executable, os.path.join(ROOT, "tools/port-drivers.py"), "--out", out, "--tree", f"host={host}"]
    cmd += [x for t in a.tree for x in ("--tree", t)]
    if pci:
        cmd += ["--pci-file", pci]
    if dtb:
        cmd += ["--dtb", dtb]
    run(cmd)
    report = json.load(open(os.path.join(out, "report.json")))
    # Narrow the port (a first bring-up enables a few subsystems at a time).
    def keep(r):
        fields = [str(r.get(k) or "") for k in ("device", "driver", "config", "match")]
        if a.include and not any(re.search(a.include, f) for f in fields):
            return False
        return not (a.exclude and any(re.search(a.exclude, f) for f in fields))
    dropped = [r for r in report if r["tree"] and not keep(r)]
    report = [r for r in report if keep(r) or not r["tree"]]
    if dropped:
        print(f"port: {len(dropped)} devices left out by --include/--exclude")
        for name in {r["tree"] for r in dropped}:
            p = os.path.join(out, f"config-{name}")
            if os.path.exists(p):
                drop = {r["config"] for r in dropped if r["tree"] == name} - {r["config"] for r in report if r["tree"] == name}
                lines = [l for l in open(p) if l.split("=")[0].strip() not in drop]
                open(p, "w").writelines(lines)
    trees = {"host": host}
    for t in a.tree:
        n, _, p = t.partition("=")
        trees[n] = os.path.expanduser(p)

    # 3. carry-in: the board fragment and the overlay
    overlay = os.path.join(out, "overlay")
    shutil.rmtree(overlay, ignore_errors=True)
    carried = {}
    for r in report:
        if r["tree"] and r["tree"] != "host":
            d = overlay_for(trees[r["tree"]], r["driver"], r["config"], overlay)
            carried.setdefault(d, []).append(r)
    frag = os.path.join(out, "config-board")
    with open(frag, "w") as f:
        f.write(f"# {a.name}: drivers for the driver host, by tools/port.py\n")
        seen = set()
        for name in trees:
            p = os.path.join(out, f"config-{name}")
            if not os.path.exists(p):
                continue
            own = {r["config"] for r in report if r["tree"] == name}
            for l in open(p):
                l = l.strip()
                if not l or l.startswith("#") or l in seen:
                    continue
                # a carried driver's own option does not exist in the host kernel
                if name != "host" and l.split("=")[0] in own:
                    continue
                seen.add(l)
                f.write(l + "\n")
    if a.config_extra:
        with open(frag, "a") as f:
            f.write(open(a.config_extra).read())
    if carried:
        with open(os.path.join(overlay, "Makefile"), "w") as f:
            f.write("# Drivers carried in from other kernel trees, by tools/port.py\n")
            for d in sorted(carried):
                f.write(f"obj-y += {d}/\n")

    # 4. build
    triage = {}
    if a.build:
        arm = a.arch == "arm64"
        work = os.path.join(ROOT, "build/deps/lkl-arm64-port" if arm else "build/deps/lkl-port")
        if arm:
            host = os.path.realpath(os.path.join(ROOT, "build/deps/lkl-arm64"))
        if not os.path.isdir(work):
            # a copy with the host build's objects: only what changes rebuilds
            print(f"port: copying the driver host's kernel tree to {work} (once)")
            run(["cp", "-a", host, work])
        env = dict(os.environ, SBPORT_CONFIG=frag)
        if arm:
            env.update(CROSS_COMPILE="aarch64-linux-gnu-", LINUXDRV_CONFIG="config-dt")
        if carried:
            env["SBPORT_OVERLAY"] = overlay
        exe = os.path.join(out, "linuxdrv")
        run(["sh", os.path.join(ROOT, "drivers/linuxdrv/build.sh"), work, exe], env=env)
        if carried:
            cur = None
            for l in open(exe + ".triage"):
                m = re.match(r"(built|left out) (\w+)", l)
                if m:
                    cur = m.group(2)
                    triage[cur] = [m.group(1)]
                elif cur:
                    triage[cur].append(l.rstrip())
        iarch = "aarch64" if arm else (a.qemu or "x86_64")
        env = dict(os.environ, LINUXDRV=exe)
        if arm:
            # the device's screen: sbui (LVGL) shows the drivers, touch, keys
            run(["sh", os.path.join(ROOT, "tools/build-sbui.sh"), iarch])
            env["SBUI"] = os.path.join(ROOT, "build", iarch, "sbui")
            if os.path.exists(os.path.join(ROOT, "boards", a.name, "firmware.txt")):
                run(["sh", os.path.join(ROOT, "tools/fetch-firmware.sh"), a.name])
                env["FIRMWARE"] = os.path.join(ROOT, "build", "firmware", a.name)
        run(["sh", os.path.join(ROOT, "tools/mkinitramfs.sh"), iarch], env=env)
        shutil.copy(os.path.join(ROOT, "build", iarch, "initramfs-drivers.cpio"), os.path.join(out, "initramfs.cpio"))

    # summary
    lines = [f"Port of {a.name} ({time.time() - t0:.0f} s)", ""]
    for r in report:
        if not r["tree"]:
            how = "no driver in any tree"
        elif r["tree"] == "host":
            how = f"{r['config']} (Linux 6.12, unchanged)"
        else:
            d = next(k for k, v in carried.items() if r in v)
            state = triage.get(d, ["carried in"])
            how = f"{r['config']} from {r['tree']}: {r['driver']} - " + (
                "carried in, builds" if state[0] == "built" else
                "carried in, needs hand porting:\n      " + "\n      ".join(state[1:]) if state[0] == "left out" else "carried in")
        lines.append(f"  {r['device']:<24} {how}")
    host_n = sum(r["tree"] == "host" for r in report)
    carried_n = sum(bool(r["tree"]) and r["tree"] != "host" for r in report)
    hand = sum(len(carried[d]) for d, st in triage.items() if st[0] == "left out")
    lines += ["", f"{host_n} from the driver host's Linux, {carried_n} carried in"
              + (f" ({hand} need hand porting)" if hand else "") + f", {len(report) - host_n - carried_n} without a driver"]
    if a.build:
        lines.append(f"driver host: {out}/linuxdrv; initramfs: {out}/initramfs.cpio")
    text = "\n".join(lines) + "\n"
    open(os.path.join(out, "PORT.txt"), "w").write(text)
    print(text, end="")


if __name__ == "__main__":
    main()
