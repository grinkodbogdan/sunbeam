#!/bin/sh
# Builds the Linux userland for the micro personality (Sunbeam-M, RV32, no
# MMU): musl 1.2.5 and BusyBox 1.36.1, static-PIE, rv32imac/ilp32.
#
#   tools/build-micro-userland.sh   -> build/riscv32/musl/, build/riscv32/busybox
#
# Needs riscv64-unknown-elf-gcc (rv32imac/ilp32 multilib), ld.lld, the
# riscv64 kernel UAPI headers (linux-libc-dev-riscv64-cross, from
# gcc-riscv64-linux-gnu), curl and a host gcc. Sources are downloaded once
# into $SUNBEAM_DEPS (default build/deps) and checked against pinned
# SHA-256 hashes. musl gets one addition: a riscv32 vfork
# (userspace/musl/riscv32-vfork.s), which 1.2.5 lacks.
set -e
ROOT=$(cd "$(dirname "$0")/.." && pwd)
DEPS=${SUNBEAM_DEPS:-$ROOT/build/deps}
OUT=$ROOT/build/riscv32
MUSL=$OUT/musl
KHDR=${KHDR:-/usr/riscv64-linux-gnu/include}
JOBS=$(nproc 2>/dev/null || echo 4)
MUSL_TGZ=musl-1.2.5.tar.gz
MUSL_SHA=a9a118bbe84d8764da0ea0d28b3ab3fae8477fc7e4085d90102b8596fc7c75e4
BB_TBZ=busybox-1.36.1.tar.bz2
BB_SHA=b8cc24c9574d809e7279c3be349795c5d5ceb6fdf19ca709f80cde50e47de314

fetch() {  # file url sha256
    if [ ! -f "$DEPS/dl/$1" ]; then
        mkdir -p "$DEPS/dl"
        curl -fsSL -o "$DEPS/dl/$1.part" "$2"
        mv "$DEPS/dl/$1.part" "$DEPS/dl/$1"
    fi
    echo "$3  $DEPS/dl/$1" | sha256sum -c --quiet - || { echo "$1: checksum mismatch" >&2; exit 1; }
}

if [ -f "$MUSL/lib/libc.a" ] && [ -x "$OUT/busybox" ] && [ "$1" != -f ]; then
    echo "micro userland: up to date ($OUT/busybox; -f rebuilds)"
    exit 0
fi
fetch $MUSL_TGZ https://musl.libc.org/releases/$MUSL_TGZ $MUSL_SHA
fetch $BB_TBZ https://busybox.net/downloads/$BB_TBZ $BB_SHA
SRC=$DEPS/src
rm -rf "$SRC/musl-1.2.5" "$SRC/busybox-1.36.1" "$DEPS/bb-rv32"
mkdir -p "$SRC"
tar -xzf "$DEPS/dl/$MUSL_TGZ" -C "$SRC"
tar -xjf "$DEPS/dl/$BB_TBZ" -C "$SRC"

echo "micro userland: musl"
mkdir -p "$SRC/musl-1.2.5/src/process/riscv32"
cp "$ROOT/userspace/musl/riscv32-vfork.s" "$SRC/musl-1.2.5/src/process/riscv32/vfork.s"
(cd "$SRC/musl-1.2.5" &&
    CC="riscv64-unknown-elf-gcc -march=rv32imac -mabi=ilp32" CFLAGS="-Os -fPIE -mno-relax" \
    AR=riscv64-unknown-elf-ar RANLIB=riscv64-unknown-elf-ranlib \
    ./configure --target=riscv32-linux-musl --prefix="$MUSL" --disable-shared >/dev/null &&
    make -j"$JOBS" >/dev/null && make install >/dev/null)
# Kernel UAPI headers (linux/, asm/): generic across XLEN on RISC-V.
for d in linux asm asm-generic mtd; do cp -r "$KHDR/$d" "$MUSL/include/"; done

echo "micro userland: busybox"
BB=$DEPS/bb-rv32
mkdir -p "$BB"
make -C "$SRC/busybox-1.36.1" O="$BB" allnoconfig >/dev/null
for k in $(grep -v '^#' "$ROOT/userspace/micro/busybox.config"); do
    sed -i "/^# CONFIG_$k is not set/d; /^CONFIG_$k=/d" "$BB/.config"
    echo "CONFIG_$k=y" >> "$BB/.config"
done
yes "" | make -C "$BB" oldconfig >/dev/null 2>&1
for k in $(grep -v '^#' "$ROOT/userspace/micro/busybox.config"); do
    grep -q "^CONFIG_$k=y" "$BB/.config" || { echo "busybox.config: $k did not take" >&2; exit 1; }
done
MUSL="$MUSL" make -C "$BB" -j"$JOBS" CC="$ROOT/tools/rv32-musl-cc" HOSTCC=gcc \
    AR=riscv64-unknown-elf-ar SKIP_STRIP=y >/dev/null
riscv64-unknown-elf-strip -o "$OUT/busybox" "$BB/busybox"
echo "micro userland: $(du -k "$OUT/busybox" | cut -f1) KiB -> $OUT/busybox"
