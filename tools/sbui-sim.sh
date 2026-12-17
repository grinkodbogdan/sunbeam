#!/bin/sh
# Runs sbui on this machine with a scripted finger and saves screenshots.
#   tools/sbui-sim.sh [script] [outdir]
# Script lines: tap X Y | swipe X1 Y1 X2 Y2 MS | drag ... (finger stays
# down) | hold MS | up X Y | wait MS | key CODE | line <driver host line>
# | shot NAME
set -e
ROOT=$(cd "$(dirname "$0")/.." && pwd)
SCRIPT=${1:-$ROOT/tools/sbui-sim/tour.txt}
OUT=${2:-$ROOT/build/sim}
mkdir -p "$OUT"
sh "$ROOT/tools/build-sbui.sh" host >/dev/null
SBUI_SIM="$SCRIPT" SBUI_OUT="$OUT" "$ROOT/build/host/sbui"
python3 - "$OUT" <<'PY'
import sys, os, glob
from PIL import Image
for p in sorted(glob.glob(os.path.join(sys.argv[1], "*.ppm"))):
    Image.open(p).save(p[:-4] + ".png")
    os.remove(p)
PY
