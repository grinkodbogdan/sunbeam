#!/bin/sh
# Builds the Windows side of the NT personality with MinGW-w64:
#   build/windows/ntdll.dll, kernel32.dll  (Sunbeam's, personalities/nt/dlls)
#   build/windows/win*.exe                 (test programs, personalities/nt/tests)
set -eu
ROOT=$(cd "$(dirname "$0")/.." && pwd)
OUT=$ROOT/build/windows
D=$ROOT/personalities/nt/dlls
CC="x86_64-w64-mingw32-gcc -O2 -Wall -fno-builtin -ffreestanding -fno-stack-protector -mno-stack-arg-probe"
mkdir -p "$OUT"
$CC -shared -nostdlib -o "$OUT/ntdll.dll" "$D/ntdll.c" "$D/ntdll.def" \
    -Wl,--entry,DllMainCRTStartup -Wl,--image-base,0x7ff800000000 -Wl,--out-implib,"$OUT/libntdll.a"
$CC -shared -nostdlib -o "$OUT/kernel32.dll" "$D/kernel32.c" -L"$OUT" -lntdll \
    -Wl,--entry,DllMainCRTStartup -Wl,--image-base,0x7ff810000000 -Wl,--out-implib,"$OUT/libkernel32.a"
for t in winhello wincrash; do
    x86_64-w64-mingw32-gcc -O2 -Wall -nostdlib -fno-stack-protector -mno-stack-arg-probe -o "$OUT/$t.exe" \
        "$ROOT/personalities/nt/tests/$t.c" -L"$OUT" -lkernel32 -Wl,--entry,mainCRTStartup -Wl,--subsystem,console
done
x86_64-w64-mingw32-strip "$OUT"/*.dll "$OUT"/*.exe
echo "build-windows: $(cd "$OUT" && ls -s *.dll *.exe | tr '\n' ' ')"
