#!/usr/bin/env python3
"""Android boot image, header version 0 (what Qualcomm's LK boot loader on
phones like the Xiaomi Mi 5 loads with `fastboot boot`/`fastboot flash boot`).

    mkbootimg.py --kernel Image.gz-dtb --ramdisk initrd.cpio --base 0x80000000 \\
        --kernel-offset 0x8000 --ramdisk-offset 0x1000000 --tags-offset 0x100 \\
        --pagesize 4096 --cmdline "..." -o boot.img
"""
import argparse
import hashlib
import struct


def pad(b, page):
    return b + b"\0" * ((-len(b)) % page)


ap = argparse.ArgumentParser()
ap.add_argument("--kernel", required=True)
ap.add_argument("--ramdisk")
ap.add_argument("--base", type=lambda s: int(s, 0), default=0x80000000)
ap.add_argument("--kernel-offset", type=lambda s: int(s, 0), default=0x8000)
ap.add_argument("--ramdisk-offset", type=lambda s: int(s, 0), default=0x1000000)
ap.add_argument("--second-offset", type=lambda s: int(s, 0), default=0xF00000)
ap.add_argument("--tags-offset", type=lambda s: int(s, 0), default=0x100)
ap.add_argument("--pagesize", type=int, default=4096)
ap.add_argument("--cmdline", default="")
ap.add_argument("--name", default="sunbeam")
ap.add_argument("-o", "--output", required=True)
a = ap.parse_args()

kernel = open(a.kernel, "rb").read()
ramdisk = open(a.ramdisk, "rb").read() if a.ramdisk else b""
cmd = a.cmdline.encode()
if len(cmd) > 512 + 1024 - 2:
    raise SystemExit("command line too long")
sha = hashlib.sha1()
for blob in (kernel, ramdisk, b""):
    sha.update(blob)
    sha.update(struct.pack("<I", len(blob)))
hdr = struct.pack(
    "<8s10I16s512s32s1024s",
    b"ANDROID!",
    len(kernel), a.base + a.kernel_offset,
    len(ramdisk), a.base + a.ramdisk_offset,
    0, a.base + a.second_offset,
    a.base + a.tags_offset,
    a.pagesize,
    0,  # header version
    0,  # os version
    a.name.encode()[:15],
    cmd[:511],
    sha.digest().ljust(32, b"\0"),
    cmd[511:],
)
with open(a.output, "wb") as f:
    f.write(pad(hdr, a.pagesize))
    f.write(pad(kernel, a.pagesize))
    f.write(pad(ramdisk, a.pagesize))
print(f"mkbootimg: {a.output}: kernel {len(kernel)} B at {a.base + a.kernel_offset:#x}, ramdisk {len(ramdisk)} B")
