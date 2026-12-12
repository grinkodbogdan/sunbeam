#!/bin/sh
# Fetches the linux-firmware files a board lists (boards/NAME/firmware.txt)
# into build/firmware/NAME, laid out as /lib/firmware.
#   tools/fetch-firmware.sh NAME
set -e
ROOT=$(cd "$(dirname "$0")/.." && pwd)
LIST=$ROOT/boards/$1/firmware.txt
OUT=$ROOT/build/firmware/$1
LF=$ROOT/build/deps/linux-firmware
[ -f "$LIST" ] || { echo "no $LIST"; exit 1; }
if [ ! -d "$LF/.git" ]; then
    git clone -q --depth 1 --filter=blob:none --sparse https://gitlab.com/kernel-firmware/linux-firmware.git "$LF"
fi
FILES=$(grep -v '^#' "$LIST" | grep .)
(cd "$LF" && git sparse-checkout set --no-cone $(for f in $FILES; do echo "/$f"; done) >/dev/null)
rm -rf "$OUT"
for f in $FILES; do
    mkdir -p "$OUT/$(dirname "$f")"
    cp "$LF/$f" "$OUT/$f"
done
echo "firmware ($1): $(echo "$FILES" | wc -l) files -> build/firmware/$1"
