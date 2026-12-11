#!/bin/sh
# Builds sbui (the device test UI) for aarch64: LVGL 9.2 (fetched once
# into build/deps/lvgl) and userspace/sbui, static.
#   tools/build-sbui.sh [ARCH] -> build/ARCH/sbui
set -e
ARCH=${1:-aarch64}
ROOT=$(cd "$(dirname "$0")/.." && pwd)
LV=$ROOT/build/deps/lvgl
[ -d "$LV/src" ] || git clone -q --depth 1 -b release/v9.2 https://github.com/lvgl/lvgl.git "$LV"
OBJ=$ROOT/build/$ARCH/sbui-obj
mkdir -p "$OBJ"
CC=${CC:-$ARCH-linux-gnu-gcc}
CFLAGS="-O2 -DLV_CONF_INCLUDE_SIMPLE -I$ROOT/userspace/sbui -I$ROOT/build/deps"
find "$LV/src" -name '*.c' | while read -r f; do
    o=$OBJ/$(echo "${f#$LV/}" | tr / _ | sed 's/\.c$/.o/')
    [ "$o" -nt "$f" ] && [ "$o" -nt "$ROOT/userspace/sbui/lv_conf.h" ] || echo "$f $o"
done | xargs -r -n 2 -P "$(nproc)" sh -c "$CC $CFLAGS -c \"\$0\" -o \"\$1\""
$CC $CFLAGS -Wall -static -o "$ROOT/build/$ARCH/sbui" "$ROOT/userspace/sbui/sbui.c" "$OBJ"/*.o -lm
${ARCH}-linux-gnu-strip "$ROOT/build/$ARCH/sbui"
echo "sbui: $(du -k "$ROOT/build/$ARCH/sbui" | cut -f1) KiB -> build/$ARCH/sbui"
