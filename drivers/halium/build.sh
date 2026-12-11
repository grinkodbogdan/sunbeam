#!/bin/sh
# drivers/halium/build.sh WORK - a vendor Android kernel as a library
# (the Halium driver host's kernel; docs/halium.md).
#
# Today: Xiaomi's Mi 5 kernel (Linux 3.18.20, MiCode gemini-m-oss) with
# LKL as it was for Linux 4.3, adapted to 3.18 by lkl-3.18.patch (133
# lines). Builds WORK/tools/lkl/lib/liblkl.a and the LKL boot test, then
# runs the test: the vendor kernel boots in a process and serves syscalls.
# Needs gcc-9 (3.18 predates newer compilers). First build: ~15 min.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
work=$1
VENDOR_URL=https://github.com/MiCode/Xiaomi_Kernel_OpenSource.git
VENDOR_REF=gemini-m-oss
VENDOR_COMMIT=c0379aae3d784d78f304ae6de13ce522f4bbd4cc
LKL_COMMIT=bc16e5b71821d8ba796a643dcbbfd9a6fdc3b170   # lkl/linux, Linux 4.3
CC=gcc-9
if [ ! -f "$work/.sunbeam-halium" ]; then
    rm -rf "$work"
    git clone -q --depth 1 -b "$VENDOR_REF" "$VENDOR_URL" "$work"
    [ "$(git -C "$work" rev-parse HEAD)" = "$VENDOR_COMMIT" ] || { echo "halium: vendor tree moved" >&2; exit 1; }
    lkl=$(mktemp -d)
    git -C "$lkl" init -q
    git -C "$lkl" fetch -q --depth 1 https://github.com/lkl/linux.git "$LKL_COMMIT"
    git -C "$lkl" -c advice.detachedHead=false checkout -q FETCH_HEAD
    cp -r "$lkl/arch/lkl" "$work/arch/"
    cp -r "$lkl/tools/lkl" "$work/tools/"
    rm -rf "$lkl"
    git -C "$work" add -A arch/lkl tools/lkl
    git -C "$work" apply --index "$here/lkl-3.18.patch"
    touch "$work/.sunbeam-halium"
fi
cd "$work/tools/lkl"
# 3.18's Kconfig records OUTPUT_FORMAT; without it make loops on silentoldconfig.
KOPT="CC=$CC HOSTCC=$CC OUTPUT_FORMAT=elf64-x86-64 KCFLAGS='-fcommon -Wno-error' KALLSYMS_EXTRA_PASS=1"
[ -f lib/lkl.o ] || make CC=$CC KOPT="$KOPT" lib/lkl.o > "$work/build.log" 2>&1 || { tail -30 "$work/build.log"; exit 1; }
make CC=$CC lib/liblkl.a tests/boot.o >> "$work/build.log" 2>&1
$CC -o tests/boot tests/boot.o lib/liblkl.a -lpthread -lrt 2>/dev/null
./tests/boot -p > "$work/boot.log" 2>&1 || true
grep -m1 "Linux version" "$work/boot.log"
echo "halium: $(grep -c passed "$work/boot.log") syscall tests passed in the vendor kernel ($work/tools/lkl/lib/liblkl.a)"
