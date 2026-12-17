#!/bin/sh
# Builds sbui (the phone's shell) for aarch64: LVGL 9.2 (fetched once
# into build/deps/lvgl) and userspace/sbui, static.
#   tools/build-sbui.sh [ARCH] -> build/ARCH/sbui
# ARCH=host builds the simulator (tools/sbui-sim.sh) with the system's cc.
set -e
ARCH=${1:-aarch64}
ROOT=$(cd "$(dirname "$0")/.." && pwd)
LV=$ROOT/build/deps/lvgl
[ -d "$LV/src" ] || git clone -q --depth 1 -b release/v9.2 https://github.com/lvgl/lvgl.git "$LV"
OBJ=$ROOT/build/$ARCH/sbui-obj
mkdir -p "$OBJ"
EXTRA=
if [ "$ARCH" = host ]; then
    CC=${CC:-cc}
    STATIC=
    STRIP=true
    # the simulator: plus the driver host's compositor, against a software GPU
    EXTRA="-DSBUI_SIM_BUILD $ROOT/drivers/linuxdrv/comp.c -lpthread"
else
    CC=${CC:-$ARCH-linux-gnu-gcc}
    STATIC=-static
    STRIP=${ARCH}-linux-gnu-strip
fi
CFLAGS="-O2 -DLV_CONF_INCLUDE_SIMPLE -I$ROOT/userspace/sbui -I$ROOT/build/deps -I$ROOT/drivers/linuxdrv"
find "$LV/src" -name '*.c' | while read -r f; do
    o=$OBJ/$(echo "${f#$LV/}" | tr / _ | sed 's/\.c$/.o/')
    [ "$o" -nt "$f" ] && [ "$o" -nt "$ROOT/userspace/sbui/lv_conf.h" ] || echo "$f $o"
done | xargs -r -n 2 -P "$(nproc)" sh -c "$CC $CFLAGS -c \"\$0\" -o \"\$1\""
python3 "$ROOT/tools/sbui-fonts.py" "$ROOT/userspace/sbui/fonts" "$OBJ/fonts.c"
$CC $CFLAGS -Wall -Wextra -Wno-unused-parameter -Wno-missing-field-initializers $STATIC -o "$ROOT/build/$ARCH/sbui" \
    "$ROOT"/userspace/sbui/*.c "$OBJ/fonts.c" "$OBJ"/*.o $EXTRA -lm
$STRIP "$ROOT/build/$ARCH/sbui"
echo "sbui: $(du -k "$ROOT/build/$ARCH/sbui" | cut -f1) KiB -> build/$ARCH/sbui"
