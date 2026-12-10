#!/bin/sh
# Builds the initramfs for one architecture: BusyBox (static), its applet
# links, a C test program and /init.
#
#   tools/mkinitramfs.sh [x86_64|aarch64]      -> build/<arch>/initramfs.cpio
#
# BusyBox comes from $BUSYBOX if set. Otherwise x86_64 uses the host's
# /bin/busybox (busybox-static) and aarch64 downloads busybox-static:arm64
# with apt (needs `dpkg --add-architecture arm64` and an arm64 apt source).
set -e
ARCH=${1:-x86_64}
ROOT=$(cd "$(dirname "$0")/.." && pwd)
OUT="$ROOT/build/$ARCH/initramfs.cpio"
STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT

case "$ARCH" in
x86_64)
    BB=${BUSYBOX:-/bin/busybox}
    CC="musl-gcc -static -O2"
    ;;
aarch64)
    BB=${BUSYBOX:-$ROOT/build/aarch64/busybox}
    if [ ! -x "$BB" ]; then
        DL=$(mktemp -d)
        (cd "$DL" && apt-get download busybox-static:arm64 >/dev/null && dpkg-deb -x busybox-static_*.deb x)
        mkdir -p "$(dirname "$BB")"
        cp "$DL/x/usr/bin/busybox" "$BB"
        rm -rf "$DL"
    fi
    CC="aarch64-linux-gnu-gcc -static -O2"
    ;;
*)
    echo "mkinitramfs: unsupported arch $ARCH" >&2
    exit 1
    ;;
esac

mkdir -p "$STAGE/bin" "$STAGE/sbin" "$STAGE/etc" "$STAGE/root" "$STAGE/tmp" "$STAGE/proc"
cp "$BB" "$STAGE/bin/busybox"
for app in sh ash ls cat echo mkdir rmdir rm cp mv ln pwd uname env sleep wc head tail \
           grep sed sort uniq tr cut find xargs printf test true false yes seq date free \
           ps kill touch stat basename dirname expr tee od hexdump md5sum sha256sum \
           clear more vi which du df id whoami hostname dmesg sync; do
    ln -s busybox "$STAGE/bin/$app"
done
$CC -o "$STAGE/bin/hello" "$ROOT/userspace/hello.c"
cat > "$STAGE/etc/motd" <<'MOTD'
Welcome to Sunbeam: a framekernel running unmodified Linux programs.
MOTD
cat > "$STAGE/init" <<'INIT'
#!/bin/sh
cat /etc/motd
echo "kernel: $(uname -sr)  machine: $(uname -m)"
exec /bin/sh
INIT
chmod 755 "$STAGE/init"
mkdir -p "$(dirname "$OUT")"
(cd "$STAGE" && find . | LC_ALL=C sort | cpio -o -H newc --quiet > "$OUT")
echo "initramfs ($ARCH): $(du -k "$OUT" | cut -f1) KiB -> $OUT"
