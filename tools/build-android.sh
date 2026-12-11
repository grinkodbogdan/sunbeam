#!/bin/sh
# Builds the Android pieces of the initramfs (after flare's xtask):
#
#   tools/build-android.sh ARCH   -> build/ARCH/droid, build/android/apks/*.apk
#
# * droid (compat/android/droid): runs APKs directly - a DEX interpreter
#   with the Java core library and Android API in Rust - as a static
#   Linux program for ARCH;
# * the test apps (compat/android/apps), built from source like any
#   Android app: javac (and kotlinc) -> d8 (R8 for Kotlin) -> aapt2,
#   against android.jar (API 35). The toolchains are downloaded once into
#   build/deps (SHA-256 pinned). Needs a JDK, zip and Rust's ARCH
#   linux-musl target.
set -eu
ARCH=$1
ROOT=$(cd "$(dirname "$0")/.." && pwd)
DEPS=${SUNBEAM_DEPS:-$ROOT/build/deps}
APKS=$ROOT/build/android/apks
case "$ARCH" in
x86_64) TRIPLE=x86_64-unknown-linux-musl ;;
aarch64) TRIPLE=aarch64-unknown-linux-musl; export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=aarch64-linux-gnu-gcc ;;
riscv64)
    # Rust's riscv64 musl target links dynamically against the system's C
    # library: link statically against our musl (tools/build-musl.sh).
    TRIPLE=riscv64gc-unknown-linux-musl
    sh "$ROOT/tools/build-musl.sh" riscv64
    W="$ROOT/build/riscv64/musl/bin/cc-static"
    printf '#!/bin/sh\nREALGCC=riscv64-linux-gnu-gcc exec "%s" -static "$@"\n' "$ROOT/build/riscv64/musl/bin/musl-gcc" > "$W"
    chmod +x "$W"
    # std asks for libunwind; GCC's unwinder provides the same symbols.
    U="$ROOT/build/riscv64/musl/unwind"
    mkdir -p "$U"
    cp "$(riscv64-linux-gnu-gcc -print-file-name=libgcc_eh.a)" "$U/libunwind.a"
    # glibc's unwinder asks glibc for _dl_find_object; musl has none, and
    # answering "not found" makes it fall back to dl_iterate_phdr.
    printf 'int _dl_find_object(void *pc, void *out) { (void)pc; (void)out; return -1; }\n' > "$U/dlfo.c"
    riscv64-linux-gnu-gcc -O2 -c -o "$U/dlfo.o" "$U/dlfo.c"
    riscv64-linux-gnu-ar rs "$U/libunwind.a" "$U/dlfo.o" 2>/dev/null
    export CARGO_TARGET_RISCV64GC_UNKNOWN_LINUX_MUSL_LINKER="$W"
    export CARGO_TARGET_RISCV64GC_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-C target-feature=+crt-static -C link-self-contained=no -L $U"
    ;;
*) echo "build-android: unsupported arch $ARCH" >&2; exit 1 ;;
esac

# droid
rustup target list --installed 2>/dev/null | grep -q "^$TRIPLE$" || rustup target add "$TRIPLE" >/dev/null
cargo build -q --release --manifest-path "$ROOT/compat/android/droid/Cargo.toml" --target "$TRIPLE" \
    --target-dir "$ROOT/target/droid"
cp "$ROOT/target/droid/$TRIPLE/release/droid" "$ROOT/build/$ARCH/droid"

# toolchains for the apps
fetch() { # name url sha256 -> unpacked directory
    d="$DEPS/android/$1"
    if [ ! -f "$d/.ok" ]; then
        mkdir -p "$DEPS/dl" "$d"
        f="$DEPS/dl/$(basename "$2")"
        [ -f "$f" ] || curl -fsSL -o "$f.part" "$2" && { [ -f "$f" ] || mv "$f.part" "$f"; }
        echo "$3  $f" | sha256sum -c --quiet - || { echo "$f: checksum mismatch" >&2; exit 1; }
        unzip -q -o "$f" -d "$d"
        touch "$d/.ok"
    fi
    echo "$d/$(ls "$d" | head -1)"
}
BT=$(fetch build-tools https://dl.google.com/android/repository/build-tools_r35.0.1_linux.zip \
    5993499f3229a021b89f87088c57242aeefaa62316bf3d69da7de40bfd5350f1)
PLATFORM=$(fetch platform https://dl.google.com/android/repository/platform-35_r02.zip \
    0988cacad01b38a18a47bac14a0695f246bc76c1b06c0eeb8eb0dc825ab0c8e0)
JAR=$PLATFORM/android.jar

mkdir -p "$APKS"
for app in "$ROOT"/compat/android/apps/*/; do
    name=$(basename "$app")
    apk="$APKS/$name.apk"
    if [ -f "$apk" ] && [ -z "$(find "$app" -newer "$apk" -type f | head -1)" ]; then
        continue
    fi
    echo "build-android: $name.apk"
    work=$(mktemp -d)
    mkdir -p "$work/classes" "$work/dex"
    java_src=$(find "$app/src" -name '*.java')
    kt_src=$(find "$app/src" -name '*.kt')
    inputs=""
    if [ -n "$kt_src" ]; then
        KC=$(fetch kotlin https://github.com/JetBrains/kotlin/releases/download/v2.1.0/kotlin-compiler-2.1.0.zip \
            b6698d5728ad8f9edcdd01617d638073191d8a03139cc538a391b4e3759ad297)
        "$KC/bin/kotlinc" -nowarn -no-reflect -jvm-target 11 -cp "$JAR" -d "$work/classes" $kt_src $java_src 2>/dev/null
        inputs="$KC/lib/kotlin-stdlib.jar"
    elif [ -n "$java_src" ]; then
        javac -nowarn --release 11 -cp "$JAR" -d "$work/classes" $java_src
    fi
    inputs="$inputs $(find "$work/classes" -name '*.class')"
    if [ -n "$kt_src" ]; then
        printf '%s\n' '-keep public class * extends android.app.Activity { public <init>(); *** on*(...); }' \
            '-dontobfuscate' '-dontwarn **' > "$work/keep.pro"
        java -cp "$BT/lib/d8.jar" com.android.tools.r8.R8 --release --min-api 24 --pg-conf "$work/keep.pro" \
            --lib "$JAR" --output "$work/dex" $inputs >/dev/null 2>&1
    else
        "$BT/d8" --min-api 24 --lib "$JAR" --output "$work/dex" $inputs
    fi
    "$BT/aapt2" link -I "$JAR" --manifest "$app/AndroidManifest.xml" -o "$apk.tmp"
    (cd "$work/dex" && zip -q "$apk.tmp" classes.dex)
    mv "$apk.tmp" "$apk"
    rm -rf "$work"
done
echo "build-android: build/$ARCH/droid ($(du -k "$ROOT/build/$ARCH/droid" | cut -f1) KiB), $(ls "$APKS" | wc -l) APKs"
