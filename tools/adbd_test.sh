#!/bin/sh
# The driver host's adb daemon (drivers/linuxdrv/adbd.c) against the real
# adb client, over TCP instead of USB: shell, push, pull, ls.
#   tools/adbd_test.sh   (make test-adbd; needs adb)
set -e
ROOT=$(cd "$(dirname "$0")/.." && pwd)
T=$(mktemp -d)
PORT=$((20000 + $$ % 20000))
gcc -DADBD_TEST -O1 -Wall -Wno-unused-result -Wno-format-truncation -I "$ROOT/build/deps/lkl-arm64/tools/lkl/include" \
    -o "$T/adbd" "$ROOT/drivers/linuxdrv/adbd.c" -lpthread -Wl,--unresolved-symbols=ignore-all
"$T/adbd" $PORT & D=$!
trap 'kill $D 2>/dev/null; adb disconnect 127.0.0.1:$PORT >/dev/null 2>&1; rm -rf "$T"' EXIT
sleep 0.5
adb connect 127.0.0.1:$PORT >/dev/null
A="adb -s 127.0.0.1:$PORT"
check() { if eval "$1"; then echo "  ok  $2"; else echo "FAIL: $2"; exit 1; fi; }
check '[ "$($A shell "echo \$((6*7))" | tr -d "\r")" = 42 ]' "adb shell runs a command"
head -c 3000000 /dev/urandom > "$T/f"
check '$A push "$T/f" "$T/out/pushed" >/dev/null && cmp -s "$T/f" "$T/out/pushed"' "adb push (3 MB, directories created)"
check '$A pull "$T/out/pushed" "$T/pulled" >/dev/null && cmp -s "$T/f" "$T/pulled"' "adb pull"
check '$A shell ls "$T/out" | grep -q pushed' "adb shell ls"
check 'printf "echo \$((1+2))x\nexit\n" | $A shell | tr -d "\r" | grep -q "3x"' "interactive adb shell"
# a real terminal (raw mode, Enter = CR): what `adb shell` from a PC does
check 'python3 "$ROOT/tools/adb_tty_check.py" "127.0.0.1:$PORT"' "interactive adb shell in a terminal (echo, Enter, backspace)"
echo "[adbd] all checks passed"
