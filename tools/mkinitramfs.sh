#!/bin/sh
# Builds the x86-64 initramfs: BusyBox (static), its applet links, a musl
# test program and /init. Output: build/initramfs.cpio
set -e
ROOT=$(cd "$(dirname "$0")/.." && pwd)
OUT="$ROOT/build/initramfs.cpio"
STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT

mkdir -p "$STAGE/bin" "$STAGE/sbin" "$STAGE/etc" "$STAGE/root" "$STAGE/tmp" "$STAGE/proc"
cp /bin/busybox "$STAGE/bin/busybox"
for app in sh ash ls cat echo mkdir rmdir rm cp mv ln pwd uname env sleep wc head tail \
           grep sed sort uniq tr cut find xargs printf test true false yes seq date free \
           ps kill touch stat basename dirname expr tee od hexdump md5sum sha256sum \
           clear more vi which du df id whoami hostname dmesg sync; do
    ln -s busybox "$STAGE/bin/$app"
done
musl-gcc -static -O2 -o "$STAGE/bin/hello" "$ROOT/userspace/hello.c"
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
echo "initramfs: $(du -k "$OUT" | cut -f1) KiB -> $OUT"
