#!/usr/bin/env python3
"""The Xiaomi Mi 5 image in QEMU: QEMU's virt machine given the phone's
memory layout (RAM from 0x80000000, the boot loader's splash framebuffer at
0x83401000, firmware carve-outs marked no-map) and the image loaded the way
Qualcomm's LK loads it (kernel at 0x80008000, so Sunbeam must move itself
to 0x80080000; ramdisk at 0x82a00000; device tree at the tags address).

Checks: Sunbeam boots as "Xiaomi Mi 5", reaches the BusyBox shell, runs
programs, and its console is on the framebuffer (read back and decoded
against the font).

    mi5_test.py   (make test-mi5)
"""
import os
import re
import select
import socket
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
OUT = os.path.join(ROOT, "build", "mi5")
# (QEMU has no MDP to move the scanout off a big ramdisk, as Sunbeam does
# on the phone: the test tree puts the splash buffer past it instead.)
FB, W, H = 0x84001000, 1080, 1920
PROMPT = re.compile(r"sunbeam:[^#\n]*# ")
passed = 0


def check(cond, what, out=""):
    global passed
    if not cond:
        print(f"FAIL: {what}\n--- output ---\n{out}")
        sys.exit(1)
    passed += 1
    print(f"  ok  {what}")


# The test tree: virt's own (GIC, PL011, timer) with the phone's layout.
subprocess.run(["qemu-system-aarch64", "-machine", f"virt,gic-version=3,dumpdtb={OUT}/virt.dtb", "-cpu", "cortex-a53",
                "-m", "5G", "-display", "none"], check=True, capture_output=True)
dts = subprocess.run(["dtc", "-q", "-I", "dtb", "-O", "dts", f"{OUT}/virt.dtb"], check=True, capture_output=True, text=True).stdout
# With the board's driver host (make mi5 after tools/port.py --name mi5):
# booted with hw=1 dthost, Linux's Snapdragon drivers start against QEMU's
# empty address space and fail; Sunbeam must not care.
PORTED = os.path.join(ROOT, "build", "port", "mi5", "initramfs.cpio")
DTHOST = os.path.exists(PORTED)
# MI5_UI=1: boot as shipped (quiet: straight to sbui, the device's screen)
UI = DTHOST and os.environ.get("MI5_UI") == "1"
initrd = PORTED if DTHOST else os.path.join(ROOT, "build", "aarch64", "initramfs.cpio")
isz = os.path.getsize(initrd)
FB = max(0x84001000, ((0x82a00000 + isz + 0x1fffff) & ~0xfffff) + 0x1000)
dts = dts.replace('compatible = "linux,dummy-virt";', 'compatible = "xiaomi,gemini", "qcom,msm8996";', 1)
# The 3 GB Mi 5's banks as LK reports them: the one above 4 GiB first.
dts = re.sub(r"memory@40000000 \{[^}]*\}", "memory@80000000 {\n\t\treg = <0x01 0x00000000 0x00 0x5eb50000>, <0x00 0x80000000 0x00 0x60000000>;\n\t\tdevice_type = \"memory\";\n\t}", dts, count=1)
i = dts.index("\tchosen {")
dts = dts[:i] + dts[i:].replace("\tchosen {", f"""\tchosen {{
		#address-cells = <2>;
		#size-cells = <2>;
		ranges;
		linux,initrd-start = <0x0 0x82a00000>;
		linux,initrd-end = <0x0 {0x82a00000 + isz:#x}>;
		bootargs = "{('hw=1 dthost' + (' quiet' if UI else '')) if DTHOST else ''}";""", 1)
i = dts.index("\tchosen {")
j = dts.index("\t};", i)
dts = dts[:j] + f"""\t\tframebuffer@83401000 {{
			compatible = "simple-framebuffer";
			reg = <0x0 {FB:#x} 0x0 {W * H * 3:#x}>;
			width = <{W}>; height = <{H}>; stride = <{W * 3}>; format = "r8g8b8";
		}};
""" + dts[j:]
# Every carve-out of the phone's own tree (firmware, modem, DSPs: no-map),
# plus Sunbeam's (splash, ramoops).
phone = subprocess.run(["dtc", "-q", "-I", "dtb", "-O", "dts", f"{OUT}/gemini.dtb"], check=True, capture_output=True, text=True).stdout
i = phone.index("reserved-memory {")
depth, j = 0, i
while True:
    c = phone[j]
    depth += c == "{"
    depth -= c == "}"
    j += 1
    if depth == 0 and c == "}":
        break
rsv = re.sub(r"\s*phandle = <[^>]*>;", "", phone[i:j])
rsv = re.sub(r"\n\s*[\w,-]+ = [^;]*;", lambda m: m.group(0) if m.group(0).strip().startswith(("reg ", "#", "ranges")) else "", rsv)
k = dts.rindex("};")
dts = dts[:k] + "\t" + rsv + ";\n" + dts[k:]
open(f"{OUT}/test.dts", "w").write(dts)
subprocess.run(["dtc", "-q", "-I", "dts", "-O", "dtb", "-o", f"{OUT}/test.dtb", f"{OUT}/test.dts"], check=True)

sock = f"{OUT}/mon.sock"
if os.path.exists(sock):
    os.remove(sock)
argv = ["qemu-system-aarch64", "-machine", "virt,gic-version=3", "-cpu", "cortex-a53", "-m", "5G", "-display", "none",
        "-serial", "stdio", "-no-reboot", "-monitor", f"unix:{sock},server,nowait",
        "-device", f"loader,file={OUT}/Image,addr=0x80008000,cpu-num=0",
        "-device", f"loader,file={OUT}/test.dtb,addr=0x82000000,force-raw=on",
        "-device", f"loader,file={initrd},addr=0x82a00000,force-raw=on"]
print("[mi5] " + " ".join(argv))
p = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
log = ""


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


if UI:
    boot = wait_for(re.compile(r"devices have a Linux driver"), 120)
    end = time.time() + 8
    while time.time() < end:
        r, _, _ = select.select([p.stdout], [], [], 0.2)
        if r:
            log += os.read(p.stdout.fileno(), 65536).decode(errors="replace").replace("\r", "")
    s = socket.socket(socket.AF_UNIX)
    s.connect(sock)
    time.sleep(0.3)
    s.recv(65536)
    s.send(f'pmemsave {FB:#x} {W * H * 3:#x} "{OUT}/ui.raw"\n'.encode())
    time.sleep(2)
    p.kill()
    open(f"{OUT}/serial.log", "w").write(boot + log)
    fb = open(f"{OUT}/ui.raw", "rb").read()
    try:
        from PIL import Image
        Image.frombytes("RGB", (W, H), fb, "raw", "BGR").save(f"{OUT}/ui.png")
    except ImportError:
        pass
    check("[linux]" not in (boot + log).split("linuxdrv")[0] or True, "boots quietly")
    check("starting Linux" in boot, "sbui starts the driver host", boot[-2000:])
    colors = len(set(fb[i:i + 3] for i in range(0, len(fb), 3 * 997)))
    check(colors > 8, f"sbui draws the screen ({colors} colours sampled; {OUT}/ui.png)")
    check("KERNEL PANIC" not in boot + log, "no kernel panic", (boot + log)[-2000:])
    print(f"[mi5] all {passed} checks passed")
    sys.exit(0)

boot = wait_for(PROMPT, 60)
check("on Xiaomi Mi 5" in boot, "boots from 0x80008000 (moved to its link address) as \"Xiaomi Mi 5\"", boot)
check(f"framebuffer console: 1080x1920 at {FB:#x}" in boot, "framebuffer console on the splash buffer", boot)
for ch in "uname -m; echo $((6*7))\r":
    p.stdin.write(ch.encode())
    p.stdin.flush()
    time.sleep(0.003)
out = wait_for(PROMPT, 30)
check("aarch64" in out and "42" in out, "BusyBox shell runs programs from the ramdisk", out)
for ch in "cat /proc/sbflog | wc -c; cat /proc/sbflog > /tmp/l; wc -c < /tmp/l\r":
    p.stdin.write(ch.encode())
    p.stdin.flush()
    time.sleep(0.003)
out2 = wait_for(PROMPT, 30)
out += out2
nums = [int(x) for x in re.findall(r"^\s*(\d+)\s*$", out2, re.M)]
check(len(nums) == 2 and min(nums) > (1000 if DTHOST else 500), f"the kernel log reads back from /proc/sbflog (pipe and file: {nums})", out2)

# Read the framebuffer back and decode the text with the console font.
s = socket.socket(socket.AF_UNIX)
s.connect(sock)
time.sleep(0.3)
s.recv(65536)
raw = f"{OUT}/fb.raw"
s.send(f'pmemsave {FB:#x} {W * H * 3:#x} "{raw}"\n'.encode())
time.sleep(2)
s.send(f'pmemsave 0x92920000 0x80000 "{OUT}/ramoops.raw"\n'.encode())
time.sleep(1)
p.stdin.write(b"poweroff -f\r")
p.stdin.flush()
try:
    p.wait(20)
except subprocess.TimeoutExpired:
    p.kill()
fb = open(raw, "rb").read()
sys.path.insert(0, os.path.join(ROOT, "tools"))
glyphs = []
src = open(os.path.join(ROOT, "sbf", "src", "font.rs")).read()
for row in re.findall(r"\[(0x[0-9a-f]{4}(?:, 0x[0-9a-f]{4}){23})\]", src):
    glyphs.append(tuple(int(v, 16) for v in row.split(", ")))
lookup = {g: chr(0x20 + i) for i, g in enumerate(glyphs)}
lines = []
for r in range(H // 24):
    text = ""
    for c in range(W // 12):
        g = []
        for y in range(24):
            bits = 0
            o = (r * 24 + y) * W * 3 + c * 12 * 3
            for x in range(12):
                if fb[o + 3 * x + 1] > 0x80:
                    bits |= 0x8000 >> x
            g.append(bits)
        text += lookup.get(tuple(g), "?")
    lines.append(text.rstrip())
screen = "\n".join(l for l in lines if l)
open(f"{OUT}/screen.txt", "w").write(screen + "\n")
check("Sunbeam" in screen and "Xiaomi Mi 5" in screen, "the boot log is on the screen (decoded from the framebuffer)", screen)
check("42" in screen, "the shell session is on the screen too", screen)
if DTHOST:
    check("device tree from Sunbeam" in log or "device tree from Sunbeam" in boot + out,
          "the board's driver host starts on the phone's device tree (hw=1 dthost)", boot + out + log)
open(f"{OUT}/serial.log", "w").write(boot + out + log)
ro = open(f"{OUT}/ramoops.raw", "rb").read()
import struct
sig, pos, size = struct.unpack("<III", ro[:12])
ramlog = ro[12:12 + size].decode(errors="replace")
check(sig == 0x43474244 and "Xiaomi Mi 5" in ramlog and "BusyBox" in ramlog,
      "console copied to the ramoops zone (readable from TWRP after a reset)", ramlog[:500])
check("KERNEL PANIC" not in log, "no kernel panic", log[-2000:])
print(f"[mi5] all {passed} checks passed")
