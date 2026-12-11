#!/bin/sh
# Builds musl (static and shared) for a Linux target with an MMU, for the
# dynamic-linking test programs in the initramfs:
#
#   tools/build-musl.sh aarch64|riscv64   -> build/<arch>/musl (bin/musl-gcc, lib/libc.so)
#
# Uses the host's cross gcc (gcc-<arch>-linux-gnu) and the musl tarball
# that tools/build-micro-userland.sh fetches (SHA-256 pinned there).
set -e
ARCH=$1
ROOT=$(cd "$(dirname "$0")/.." && pwd)
DEPS=${SUNBEAM_DEPS:-$ROOT/build/deps}
OUT=$ROOT/build/$ARCH/musl
MUSL_TGZ=musl-1.2.5.tar.gz
MUSL_SHA=a9a118bbe84d8764da0ea0d28b3ab3fae8477fc7e4085d90102b8596fc7c75e4
JOBS=$(nproc 2>/dev/null || echo 4)
case "$ARCH" in aarch64|riscv64) ;; *) echo "build-musl: unsupported arch $ARCH" >&2; exit 1 ;; esac

if [ -f "$OUT/lib/libc.so" ] && [ -x "$OUT/bin/musl-gcc" ]; then
    exit 0
fi
if [ ! -f "$DEPS/dl/$MUSL_TGZ" ]; then
    mkdir -p "$DEPS/dl"
    curl -fsSL -o "$DEPS/dl/$MUSL_TGZ.part" "https://musl.libc.org/releases/$MUSL_TGZ"
    mv "$DEPS/dl/$MUSL_TGZ.part" "$DEPS/dl/$MUSL_TGZ"
fi
echo "$MUSL_SHA  $DEPS/dl/$MUSL_TGZ" | sha256sum -c --quiet - || { echo "$MUSL_TGZ: checksum mismatch" >&2; exit 1; }
SRC=$(mktemp -d)
trap 'rm -rf "$SRC"' EXIT
tar -xzf "$DEPS/dl/$MUSL_TGZ" -C "$SRC"
echo "musl ($ARCH): building"
(cd "$SRC/musl-1.2.5" &&
    CC="$ARCH-linux-gnu-gcc" AR="$ARCH-linux-gnu-ar" RANLIB="$ARCH-linux-gnu-ranlib" CFLAGS="-Os" ./configure --target="$ARCH-linux-musl" --prefix="$OUT" \
        --syslibdir=/lib --enable-wrapper=gcc >"$SRC/log" 2>&1 &&
    make -j"$JOBS" >>"$SRC/log" 2>&1 && make install >>"$SRC/log" 2>&1) || {
    tail -20 "$SRC/log" >&2
    exit 1
}
"$ARCH-linux-gnu-strip" "$OUT/lib/libc.so"
echo "musl ($ARCH): $(du -k "$OUT/lib/libc.so" | cut -f1) KiB libc.so -> $OUT"
