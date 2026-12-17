#!/bin/sh
# drivers/linuxdrv/build.sh LKL_SRC OUT - the Linux driver host.
#
# CROSS_COMPILE=aarch64-linux-gnu- builds it for ARM64 (phones, boards);
# LINUXDRV_CONFIG names the base configuration (default config-qemu, the
# PC test machine; config-dt-qemu for device-tree boards).
#
# LKL (github.com/lkl/linux, Linux 6.12, the commit flare and QRT use),
# configured with config-qemu (PCI and the drivers of the test machine,
# without file systems), linked with linuxdrv.c into one static program.
# LKL's own VFIO PCI backend (tools/lkl/lib/vfio_pci.c) talks to Sunbeam's
# /dev/vfio. First build: about 30 minutes on 2 cores.
#
# For a ported board (tools/port.py): SBPORT_CONFIG is the board's config
# fragment, added after config-qemu; SBPORT_OVERLAY is a directory of
# drivers carried in from other kernel trees (Android vendor drivers),
# built into the library as drivers/sbport. Each carried driver is first
# compiled on its own; one that does not build against this kernel is
# left out and its errors go to OUT.triage instead of failing the build.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
src=$(cd "$1" 2>/dev/null && pwd -P || echo "$1") # real path: make matches its targets by name
out=$2
mkdir -p "$(dirname "$out")"
COMMIT=d0f76a77e8c2ca68bd7d96190b8da09040eab072
if ! git -C "$src" rev-parse --git-dir >/dev/null 2>&1; then
    git init -q "$src"
    git -C "$src" remote add origin https://github.com/lkl/linux.git
fi
if [ "$(git -C "$src" rev-parse HEAD 2>/dev/null)" != "$COMMIT" ]; then
    git -C "$src" fetch -q --depth 1 origin "$COMMIT"
    git -C "$src" -c advice.detachedHead=false checkout -q FETCH_HEAD
fi
cd "$src"
# Sunbeam's device-tree support: the board's tree from /dev/sunbeam-hw,
# its interrupt controller replaced by host-forwarded interrupts.
# (A tree with an older version of the patch gets it swapped. patch(1),
# not git: build trees may be plain copies.)
if ! cmp -s "$here/lkl/sunbeam-dt.patch" .sunbeam-dt.patch; then
    if [ -f .sunbeam-dt.patch ]; then
        patch -s -R -p1 < .sunbeam-dt.patch
    elif patch -s -R -p1 --dry-run < "$here/lkl/sunbeam-dt.patch" >/dev/null 2>&1; then
        patch -s -R -p1 < "$here/lkl/sunbeam-dt.patch" # applied by hand earlier
    fi
    patch -s -p1 < "$here/lkl/sunbeam-dt.patch"
fi
cp "$here/lkl/sunbeam-dt.patch" .sunbeam-dt.patch
CROSS=${CROSS_COMPILE:-}
BASE=$here/${LINUXDRV_CONFIG:-config-qemu}
frag=$(mktemp)
trap 'rm -f "$frag"' EXIT
# config-dt-* build on the generic device-tree base
case "$BASE" in *config-dt-*) DTBASE=$here/config-dt ;; *) DTBASE=/dev/null ;; esac
cat "$DTBASE" > "$frag"
cat "$BASE" >> "$frag"
[ -n "${SBPORT_CONFIG:-}" ] && cat "$SBPORT_CONFIG" >> "$frag"
# The carried-in drivers: drivers/sbport, hooked into drivers/Makefile.
rm -rf drivers/sbport
sed -i '/^obj-y += sbport\/$/d' drivers/Makefile
if [ -n "${SBPORT_OVERLAY:-}" ]; then
    cp -r "$SBPORT_OVERLAY" drivers/sbport
    echo 'obj-y += sbport/' >> drivers/Makefile
fi
want=$( (echo "$CROSS"; cat "$here/lkl/sunbeam-dt.patch"; cat "$frag"; [ -n "${SBPORT_OVERLAY:-}" ] && find "$SBPORT_OVERLAY" -type f | sort | xargs cat) | sha256sum | cut -d' ' -f1)
if [ "$(cat .sunbeam-config 2>/dev/null)" != "$want" ]; then
    make ARCH=lkl CROSS_COMPILE="$CROSS" defconfig >/dev/null
    make -C tools/lkl CROSS_COMPILE="$CROSS" "$src/.config" >/dev/null 2>&1 || true
    cat "$frag" >> .config
    make ARCH=lkl CROSS_COMPILE="$CROSS" olddefconfig >/dev/null 2>&1
    for kv in $(grep -hE '^CONFIG_[A-Za-z0-9_]+=y' "$BASE" "$DTBASE" | sort -u); do
        grep -q "^$kv$" .config || { echo "linuxdrv/build.sh: ${kv%=*} did not take" >&2; exit 1; }
    done
    # A board's options can name symbols this kernel lacks (an Android
    # tree's architecture options): reported, not fatal.
    if [ -n "${SBPORT_CONFIG:-}" ]; then
        for kv in $(grep -E '^CONFIG_[A-Za-z0-9_]+=y' "$SBPORT_CONFIG"); do
            grep -q "^$kv$" .config || echo "linuxdrv/build.sh: ${kv%=*} is not in this kernel (skipped)" >&2
        done
    fi
    echo "$want" > .sunbeam-config
fi
if [ -n "${SBPORT_OVERLAY:-}" ]; then
    : > "$out.triage"
    make ARCH=lkl CROSS_COMPILE="$CROSS" prepare >/dev/null 2>&1
    for d in $(sed -n 's/^obj-y += \(.*\)\/$/\1/p' drivers/sbport/Makefile); do
        if make ARCH=lkl CROSS_COMPILE="$CROSS" -k "drivers/sbport/$d/" > "$out.triage.$d" 2>&1; then
            echo "built $d" >> "$out.triage"
        else
            { echo "left out $d:"; grep -E ": (fatal )?error:" "$out.triage.$d" | head -15; } >> "$out.triage"
            sed -i "\|^obj-y += $d/\$|d" drivers/sbport/Makefile
        fi
        rm -f "$out.triage.$d"
    done
fi
make -C tools/lkl CROSS_COMPILE="$CROSS" -j"$(nproc)" "$src/tools/lkl/lib/lkl.o" "$src/tools/lkl/liblkl.a" >"$out.log" 2>&1 || { tail -30 "$out.log"; exit 1; }
"${CROSS}gcc" -static -O2 -Wall -Wno-format-truncation -Wno-unused-result -Wno-pointer-sign -I tools/lkl/include -o "$out" "$here/linuxdrv.c" "$here/dthost.c" "$here/adbd.c" "$here/wifi.c" "$here/smmu.c" "$here/gpu.c" "$here/comp.c" "$here/periph.c" "$here/media.c" -I "$here/third_party/sbc" "$here"/third_party/sbc/sbc.c "$here"/third_party/sbc/sbc_primitives*.c tools/lkl/liblkl.a -lpthread -lrt -lm
"${CROSS}strip" "$out"
echo "linuxdrv: $out ($(du -h "$out" | cut -f1))"
