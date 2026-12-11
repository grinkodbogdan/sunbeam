#!/bin/sh
# drivers/linuxdrv/build.sh LKL_SRC OUT - the Linux driver host.
#
# LKL (github.com/lkl/linux, Linux 6.12, the commit flare and QRT use),
# configured with config-qemu (PCI and the drivers of the test machine,
# without file systems), linked with linuxdrv.c into one static program.
# LKL's own VFIO PCI backend (tools/lkl/lib/vfio_pci.c) talks to Sunbeam's
# /dev/vfio. First build: about 30 minutes on 2 cores.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
src=$1
out=$2
COMMIT=d0f76a77e8c2ca68bd7d96190b8da09040eab072
if [ ! -d "$src/.git" ]; then
    git init -q "$src"
    git -C "$src" remote add origin https://github.com/lkl/linux.git
fi
if [ "$(git -C "$src" rev-parse HEAD 2>/dev/null)" != "$COMMIT" ]; then
    git -C "$src" fetch -q --depth 1 origin "$COMMIT"
    git -C "$src" -c advice.detachedHead=false checkout -q FETCH_HEAD
fi
cd "$src"
want=$(sha256sum "$here/config-qemu" | cut -d' ' -f1)
if [ "$(cat .sunbeam-config 2>/dev/null)" != "$want" ]; then
    make ARCH=lkl defconfig >/dev/null
    make -C tools/lkl "$src/.config" >/dev/null 2>&1 || true
    cat "$here/config-qemu" >> .config
    make ARCH=lkl olddefconfig >/dev/null 2>&1
    for kv in $(grep -E '^CONFIG_[A-Za-z0-9_]+=y' "$here/config-qemu"); do
        grep -q "^$kv$" .config || { echo "linuxdrv/build.sh: ${kv%=*} did not take" >&2; exit 1; }
    done
    echo "$want" > .sunbeam-config
fi
make -C tools/lkl -j"$(nproc)" "$src/tools/lkl/lib/lkl.o" "$src/tools/lkl/liblkl.a" >"$out.log" 2>&1 || { tail -30 "$out.log"; exit 1; }
gcc -static -O2 -Wall -I tools/lkl/include -o "$out" "$here/linuxdrv.c" tools/lkl/liblkl.a -lpthread -lrt
strip "$out"
echo "linuxdrv: $out ($(du -h "$out" | cut -f1))"
