#!/usr/bin/env python3
"""Regenerates sbf/src/font.rs: printable ASCII from DejaVu Sans Mono
(Bitstream Vera / DejaVu license, which permits embedding) as 12x24
bitmaps for the framebuffer console."""
import os
from PIL import Image, ImageDraw, ImageFont

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
W, H = 12, 24
f = ImageFont.truetype("/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf", 19)
rows = []
for c in range(0x20, 0x7F):
    im = Image.new("L", (W, H), 0)
    ImageDraw.Draw(im).text((0, 1), chr(c), font=f, fill=255)
    px = im.load()
    rows.append([sum(1 << (15 - x) for x in range(W) if px[x, y] > 100) for y in range(H)])
out = ["//! 12x24 console font: printable ASCII rendered from DejaVu Sans Mono",
       "//! (Bitstream Vera / DejaVu license, which permits embedding) by",
       "//! tools/gen-font.py. Row bits: MSB = leftmost pixel.", "",
       "pub(crate) const W: usize = 12;", "pub(crate) const H: usize = 24;", "",
       "pub(crate) static GLYPHS: [[u16; 24]; 95] = ["]
out += ["    [" + ", ".join(f"0x{v:04x}" for v in g) + "]," for g in rows]
out.append("];")
open(os.path.join(ROOT, "sbf", "src", "font.rs"), "w").write("\n".join(out) + "\n")
