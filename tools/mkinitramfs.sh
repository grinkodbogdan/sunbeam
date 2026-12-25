#!/bin/sh
# Builds the initramfs for one architecture: BusyBox (static), its applet
# links, a C test program and /init.
#
#   tools/mkinitramfs.sh [x86_64|aarch64|riscv64|riscv32]  -> build/<arch>/initramfs.cpio
#
# BusyBox comes from $BUSYBOX if set. Otherwise x86_64 uses the host's
# /bin/busybox (busybox-static); aarch64 and riscv64 use Ubuntu's
# busybox-static for that architecture: `apt-get download` if an apt source
# for it is configured, else the same version straight from the Ubuntu
# ports archive. The C test program needs musl-gcc (x86_64) or the
# <arch>-linux-gnu-gcc cross compiler with its static glibc.
#
# riscv32 (Sunbeam-M, no MMU) gets the micro initramfs instead: /init and
# /bin/child from userspace/micro, static-PIE ELF32 built with
# riscv64-unknown-elf-gcc (rv32imac/ilp32 multilib) and linked by ld.lld.
set -e
ARCH=${1:-x86_64}
ROOT=$(cd "$(dirname "$0")/.." && pwd)
OUT="$ROOT/build/$ARCH/initramfs.cpio"
STAGE=$(mktemp -d)
trap 'rm -rf "$STAGE"' EXIT

if [ "$ARCH" = riscv32 ]; then
    SRC="$ROOT/userspace/micro"
    CC="riscv64-unknown-elf-gcc -march=rv32imac -mabi=ilp32 -Os -fPIE -fvisibility=hidden -ffreestanding -fno-builtin -nostdlib -mno-relax -Wall"
    LIBGCC=$(riscv64-unknown-elf-gcc -march=rv32imac -mabi=ilp32 -print-libgcc-file-name)
    OBJ="$ROOT/build/$ARCH/micro"
    mkdir -p "$OBJ" "$STAGE/bin" "$STAGE/etc" "$STAGE/tmp"
    $CC -c -o "$OBJ/crt.o" "$SRC/crt.S"
    $CC -c -o "$OBJ/rt.o" "$SRC/rt.c"
    for p in init child; do
        $CC -c -o "$OBJ/$p.o" "$SRC/$p.c"
        ld.lld -m elf32lriscv -static -pie --no-dynamic-linker -z text --gc-sections -s \
            -o "$OBJ/$p" "$OBJ/crt.o" "$OBJ/rt.o" "$OBJ/$p.o" "$LIBGCC"
    done
    cp "$OBJ/init" "$STAGE/init"
    cp "$OBJ/child" "$STAGE/bin/child"
    echo "Welcome to Sunbeam-M: Linux programs without an MMU." > "$STAGE/etc/motd"
    # BusyBox and a musl program, when tools/build-micro-userland.sh has
    # built them: /init hands the console to /bin/sh after its checks.
    BB=${BUSYBOX:-$ROOT/build/$ARCH/busybox}
    if [ -x "$BB" ] && [ -f "$ROOT/build/$ARCH/musl/lib/libc.a" ]; then
        cp "$BB" "$STAGE/bin/busybox"
        for app in sh echo printf test [ true false cat ls mkdir rm rmdir cp mv ln touch pwd \
                   uname sleep seq wc head tail env date yes basename dirname expr stat uptime \
                   free dmesg kill hostname grep egrep sed tr cut sort uniq od hexdump md5sum \
                   sha256sum xargs find timeout ps mount chmod sync; do
            ln -s busybox "$STAGE/bin/$app"
        done
        MUSL="$ROOT/build/$ARCH/musl" "$ROOT/tools/rv32-musl-cc" -Os -Wall \
            -o "$OBJ/hello" "$SRC/hello.c"
        riscv64-unknown-elf-strip -o "$STAGE/bin/hello" "$OBJ/hello"
    fi
    mkdir -p "$(dirname "$OUT")"
    (cd "$STAGE" && find . | LC_ALL=C sort | cpio -o -H newc --quiet > "$OUT")
    echo "initramfs ($ARCH): $(du -k "$OUT" | cut -f1) KiB -> $OUT"
    exit 0
fi

case "$ARCH" in
x86_64)
    BB=${BUSYBOX:-/bin/busybox}
    CC="musl-gcc -static -O2 -s"
    ;;
aarch64|riscv64)
    BB=${BUSYBOX:-$ROOT/build/$ARCH/busybox}
    DEBARCH=$ARCH
    [ "$ARCH" = aarch64 ] && DEBARCH=arm64
    if [ ! -x "$BB" ]; then
        DL=$(mktemp -d)
        if ! (cd "$DL" && apt-get download "busybox-static:$DEBARCH" >/dev/null 2>&1); then
            VER=$(dpkg-query -W -f '${Version}' busybox-static 2>/dev/null | sed 's/^[0-9]*://')
            [ -n "$VER" ] || { echo "mkinitramfs: install busybox-static (its version picks the $DEBARCH package)" >&2; exit 1; }
            curl -sfL -o "$DL/busybox-static_${VER}_$DEBARCH.deb" \
                "http://ports.ubuntu.com/ubuntu-ports/pool/main/b/busybox/busybox-static_${VER}_$DEBARCH.deb"
        fi
        (cd "$DL" && dpkg-deb -x busybox-static_*.deb x)
        mkdir -p "$(dirname "$BB")"
        cp "$DL/x/usr/bin/busybox" "$BB"
        rm -rf "$DL"
    fi
    CC="$ARCH-linux-gnu-gcc -static -O2 -s"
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
           clear more vi which du df id whoami hostname dmesg sync setsid; do
    ln -s busybox "$STAGE/bin/$app"
done
# musl for hello (static) and the dynamic-linking test; the pthreads test
# uses the distribution's C library ($CC: musl on x86-64, glibc on the
# others), so both libcs' thread code runs.
case "$ARCH" in
x86_64)
    DYNCC="musl-gcc"
    LIBC_SO=/lib/x86_64-linux-musl/libc.so
    ;;
*)
    sh "$ROOT/tools/build-musl.sh" "$ARCH"
    DYNCC="env REALGCC=$ARCH-linux-gnu-gcc $ROOT/build/$ARCH/musl/bin/musl-gcc"
    LIBC_SO=$ROOT/build/$ARCH/musl/lib/libc.so
    ;;
esac
$DYNCC -static -O2 -s -o "$STAGE/bin/hello" "$ROOT/userspace/hello.c"
$CC -pthread -o "$STAGE/bin/threads" "$ROOT/userspace/threads.c"
# (not next to droid: the Android test machines have 8 MB)
[ -n "${ANDROID:-}" ] || $CC -pthread -o "$STAGE/bin/linux-compat" "$ROOT/userspace/linux-compat.c"
# The UAPI test programs (VFIO, Binder) are small musl programs; musl-gcc
# does not search the kernel's UAPI headers, so point it at the host's
# (x86-64) or the cross compiler's.
KINC=$(mktemp -d)
if [ "$ARCH" = x86_64 ]; then
    ln -s /usr/include/linux /usr/include/asm-generic "$KINC/"
    ln -s /usr/include/x86_64-linux-gnu/asm "$KINC/asm"
else
    ln -s /usr/$ARCH-linux-gnu/include/linux /usr/$ARCH-linux-gnu/include/asm-generic /usr/$ARCH-linux-gnu/include/asm "$KINC/"
fi
$DYNCC -static -O2 -s -idirafter "$KINC" -o "$STAGE/bin/vfio-test" "$ROOT/userspace/vfio-test.c"
$DYNCC -static -O2 -s -idirafter "$KINC" -o "$STAGE/bin/binder-test" "$ROOT/userspace/binder-test.c"
$DYNCC -static -O2 -s -idirafter "$KINC" -o "$STAGE/bin/hw-test" "$ROOT/userspace/hw-test.c"
rm -rf "$KINC"
# (On RV64 QEMU puts the device tree 3.5 MB past the ramdisk's start:
# the Android image has to stay below that, without the hardware tests.)
[ -z "${ANDROID:-}" ] || rm -f "$STAGE/bin/vfio-test" "$STAGE/bin/hw-test"
# Dynamic linking: musl's ld.so (which is also its libc.so), a shared
# library of our own, and a program using both (and dlopen).
mkdir -p "$STAGE/lib"
cp "$LIBC_SO" "$STAGE/lib/ld-musl-$ARCH.so.1"
$DYNCC -O2 -s -shared -fPIC -o "$STAGE/lib/libgreet.so" "$ROOT/userspace/dyn/greet.c"
$DYNCC -O2 -s -o "$STAGE/bin/dyn" "$ROOT/userspace/dyn/dyn.c" -L"$STAGE/lib" -lgreet
cat > "$STAGE/etc/motd" <<'MOTD'
Welcome to Sunbeam: a framekernel running unmodified Linux programs.
MOTD
cat > "$STAGE/init" <<'INIT'
#!/bin/sh
# quiet on the kernel command line: no boot text, straight to the device's
# screen (sbui) when there is one.
quiet=; grep -qw quiet /proc/cmdline 2>/dev/null && quiet=1
if [ -z "$quiet" ]; then
    cat /etc/motd
    echo "kernel: $(uname -sr)  machine: $(uname -m)"
fi
# dthost on the kernel command line: start Linux's drivers on the board's
# own devices. Quiet, with a screen and sbui, sbui starts and shows them.
if [ -x /bin/linuxdrv ] && grep -qw dthost /proc/cmdline 2>/dev/null; then
    if [ -n "$quiet" ] && [ -x /bin/sbui ] && [ -e /dev/fb0 ]; then
        /bin/sbui
    else
        /bin/linuxdrv --dt -m 192 -t 0 &
    fi
fi
exec /bin/sh
INIT
chmod 755 "$STAGE/init"
# Android: droid and the test apps (ANDROID=1, after tools/build-android.sh).
if [ -n "${ANDROID:-}" ]; then
    mkdir -p "$STAGE/data/app"
    cp "$ROOT/build/$ARCH/droid" "$STAGE/bin/droid"
    cp "$ROOT"/build/android/apks/*.apk "$STAGE/data/app/"
    OUT="$ROOT/build/$ARCH/initramfs-android.cpio"
fi
# Windows: Sunbeam's ntdll/kernel32 in C:\Windows\System32 and the test
# program (WINDOWS=1, x86_64, after tools/build-windows.sh).
if [ -n "${WINDOWS:-}" ]; then
    mkdir -p "$STAGE/windows/system32" "$STAGE/tmp"
    cp "$ROOT"/build/windows/*.dll "$STAGE/windows/system32/"
    cp "$ROOT"/build/windows/*.exe "$STAGE/bin/"
    OUT="$ROOT/build/$ARCH/initramfs-windows.cpio"
fi
# The driver host (Linux's drivers in a process; large, so only in the
# drivers image): LINUXDRV=path/to/linuxdrv tools/mkinitramfs.sh x86_64
if [ -n "${LINUXDRV:-}" ]; then
    cp "$LINUXDRV" "$STAGE/bin/linuxdrv"
    [ -n "${SBUI:-}" ] && cp "$SBUI" "$STAGE/bin/sbui"
    $DYNCC -static -O2 -s -o "$STAGE/bin/sbctl" "$ROOT/userspace/sbctl.c"
    ln -sf sbctl "$STAGE/bin/wifi"
    ln -sf sbctl "$STAGE/bin/gpu"
    ln -sf sbctl "$STAGE/bin/bt"
    # firmware the device does not carry (tools/fetch-firmware.sh)
    if [ -n "${FIRMWARE:-}" ] && [ -d "$FIRMWARE" ]; then
        mkdir -p "$STAGE/lib/firmware"
        cp -r "$FIRMWARE"/. "$STAGE/lib/firmware/"
    fi
    for app in reboot poweroff mount umount dd; do ln -sf busybox "$STAGE/bin/$app"; done
    OUT="$ROOT/build/$ARCH/initramfs-drivers.cpio"
fi
mkdir -p "$(dirname "$OUT")"
(cd "$STAGE" && find . | LC_ALL=C sort | cpio -o -H newc --quiet > "$OUT")
echo "initramfs ($ARCH): $(du -k "$OUT" | cut -f1) KiB -> $OUT"
