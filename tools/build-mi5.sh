#!/bin/sh
# The Xiaomi Mi 5 image: build/mi5/boot.img (Android boot image for
# Qualcomm's boot loader: `fastboot boot build/mi5/boot.img`).
#
#   kernel:  Sunbeam for the Mi 5 (BOARD=mi5), gzipped, with the device
#            tree appended (Image.gz-dtb, what LK expects)
#   tree:    mainline msm8996-xiaomi-gemini.dts (msm8996-mainline 6.12,
#            sparse checkout of the device trees) + boards/mi5/sunbeam.dtsi
#   ramdisk: the AArch64 initramfs (build/aarch64/initramfs*.cpio)
# Header addresses as postmarketOS uses for this phone; the Mi 5's LK puts
# the kernel at 0x80080000 and the ramdisk at 0x82a00000 whatever they say.
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
OUT=$ROOT/build/mi5
DT=$ROOT/build/deps/msm8996-dts
mkdir -p "$OUT"
if [ ! -f "$DT/.done" ]; then
    rm -rf "$DT"
    git clone -q --depth 1 --filter=blob:none --sparse -b msm8996-stable-6.12.y \
        https://gitlab.com/msm8996-mainline/linux.git "$DT"
    git -C "$DT" sparse-checkout set arch/arm64/boot/dts/qcom include/dt-bindings include/uapi/linux scripts/dtc/include-prefixes drivers/power/supply drivers/mfd include/soc/qcom
    touch "$DT/.done"
elif [ ! -d "$DT/include/soc/qcom" ]; then
    git -C "$DT" sparse-checkout add drivers/power/supply drivers/mfd include/soc/qcom
fi
Q=$DT/arch/arm64/boot/dts/qcom
{ cat "$Q/msm8996-xiaomi-gemini.dts"; echo '#include "sunbeam-mi5.dtsi"'; } > "$OUT/gemini.dts"
cp "$ROOT/boards/mi5/sunbeam.dtsi" "$OUT/sunbeam-mi5.dtsi"
cpp -nostdinc -undef -D__DTS__ -x assembler-with-cpp -I "$DT/include" -I "$Q" -I "$OUT" \
    -I "$DT/scripts/dtc/include-prefixes" "$OUT/gemini.dts" -o "$OUT/gemini.pp.dts"
dtc -q -I dts -O dtb -o "$OUT/gemini.dtb" "$OUT/gemini.pp.dts"
llvm-objcopy -O binary "$ROOT/target/mi5/aarch64-unknown-none-softfloat/release/sunbeam" "$OUT/Image" 2>/dev/null ||
    aarch64-linux-gnu-objcopy -O binary "$ROOT/target/mi5/aarch64-unknown-none-softfloat/release/sunbeam" "$OUT/Image"
gzip -9 -n -c "$OUT/Image" > "$OUT/Image.gz"
cat "$OUT/Image.gz" "$OUT/gemini.dtb" > "$OUT/Image.gz-dtb"
RAMDISK=${RAMDISK:-$ROOT/build/aarch64/initramfs.cpio}
python3 "$ROOT/tools/mkbootimg.py" --kernel "$OUT/Image.gz-dtb" --ramdisk "$RAMDISK" \
    --base 0x80000000 --kernel-offset 0x8000 --ramdisk-offset 0x2a00000 --tags-offset 0x100 \
    --pagesize 4096 --cmdline "${CMDLINE:-}" -o "$OUT/boot.img"
SZ=$(stat -c %s "$OUT/boot.img")
echo "boot.img: $((SZ / 1024)) KiB ($SZ bytes) -> $OUT/boot.img"
if [ "$SZ" -ge 37748736 ]; then
    echo "build-mi5.sh: boot.img ($SZ bytes) exceeds 36 MiB LK limit!" >&2
    exit 1
fi
