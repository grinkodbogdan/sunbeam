#!/bin/sh
# Fetches the tools the ESP32-S3 (Xtensa) target needs beyond Rust, from
# Espressif's official GitHub releases, checked against pinned SHA-256
# hashes (taken from the releases' published checksum files):
#
#   * xtensa-esp-elf binutils: GNU ld/objcopy configured for the ESP32-S3
#     core (ld.lld cannot link Xtensa). Rust's own LLVM compiles the code.
#   * Espressif's QEMU fork, which emulates the ESP32-S3 SoC (UART, timers,
#     interrupt matrix, flash), for `make ARCH=esp32s3 test`.
#
#   tools/get-xtensa-tools.sh   -> build/deps/xtensa-esp-elf, build/deps/qemu-esp
#
# Downloads go to $SUNBEAM_DEPS (default build/deps) once.
set -e
ROOT=$(cd "$(dirname "$0")/.." && pwd)
DEPS=${SUNBEAM_DEPS:-$ROOT/build/deps}
GCC_REL=esp-16.2.0_20261109
GCC_TXZ=xtensa-esp-elf-16.2.0_20261109-x86_64-linux-gnu.tar.xz
GCC_SHA=085098d02d56c7b2c8942ccb3c934b610adb57aa5b687e3fc1fc4e26b8f2fe40
QEMU_REL=esp-develop-9.2.2-20261109
QEMU_TXZ=qemu-xtensa-softmmu-esp_develop_9.2.2_20261109-x86_64-linux-gnu.tar.xz
QEMU_SHA=fbc3bffa9fa71192847969a627a584aabe2e86d85bed4902a096ff06c2b8a815

fetch() {  # file url sha256
    if [ ! -f "$DEPS/dl/$1" ]; then
        mkdir -p "$DEPS/dl"
        curl -fsSL -o "$DEPS/dl/$1.part" "$2"
        mv "$DEPS/dl/$1.part" "$DEPS/dl/$1"
    fi
    echo "$3  $DEPS/dl/$1" | sha256sum -c --quiet - || { echo "$1: checksum mismatch" >&2; exit 1; }
}

if [ ! -x "$DEPS/xtensa-esp-elf/bin/xtensa-esp32s3-elf-ld" ]; then
    fetch $GCC_TXZ https://github.com/espressif/crosstool-NG/releases/download/$GCC_REL/$GCC_TXZ $GCC_SHA
    rm -rf "$DEPS/xtensa-esp-elf"
    tar -xJf "$DEPS/dl/$GCC_TXZ" -C "$DEPS"
fi
if [ ! -x "$DEPS/qemu-esp/bin/qemu-system-xtensa" ]; then
    fetch $QEMU_TXZ https://github.com/espressif/qemu/releases/download/$QEMU_REL/$QEMU_TXZ $QEMU_SHA
    rm -rf "$DEPS/qemu-esp" "$DEPS/qemu"
    tar -xJf "$DEPS/dl/$QEMU_TXZ" -C "$DEPS"
    mv "$DEPS/qemu" "$DEPS/qemu-esp"
fi
echo "xtensa tools: $DEPS/xtensa-esp-elf/bin, $DEPS/qemu-esp/bin"
