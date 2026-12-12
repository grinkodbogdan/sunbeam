#!/bin/sh
# Makes a userdata image for the Mi 5 media player: the given music folders
# in /music of a fresh ext4 file system, as an Android sparse image for
#   fastboot flash userdata OUT.img
# (That replaces everything on userdata: Android's data is gone.)
#   tools/mi5-music-userdata.sh OUT.img FOLDER...   [SIZE=2G]
set -e
out=$1; shift
[ -n "$out" ] && [ $# -gt 0 ] || { echo "usage: $0 OUT.img FOLDER..."; exit 1; }
w=$(mktemp -d)
mkdir -p "$w/root/music"
for d in "$@"; do
    dest="$w/root/music/$(basename "$d")"
    mkdir -p "$dest"
    # (macOS "._" resource forks left out)
    find "$d" -type f ! -name '._*' -exec cp {} "$dest/" \;
done
chmod -R a+rwX "$w/root"
truncate -s "${SIZE:-2G}" "$w/raw"
mke2fs -q -t ext4 -L sunbeam-data -b 4096 -O ^metadata_csum -E root_owner=0:0 -d "$w/root" "$w/raw"
python3 "$(dirname "$0")/sparse-image.py" "$w/raw" "$out"
rm -rf "$w"
echo "$out: flash with: fastboot flash userdata $out"
