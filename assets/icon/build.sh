#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Regenerates every icon file from the two SVG masters.
# Needs rsvg-convert (librsvg) and python3; the .icns step needs macOS iconutil.
#   tkmviewer.svg        full-bleed: window icon, Windows .ico, Linux, favicon
#   tkmviewer-macos.svg  Apple icon grid (824 pt square + shadow): .icns
set -e
cd "$(dirname "$0")"
mkdir -p png
for s in 16 24 32 48 64 128 256 512 1024; do
    rsvg-convert -w $s -h $s tkmviewer.svg -o png/tkmviewer-$s.png
done
# Window/Dock icon when the macOS binary runs outside an .app bundle.
rsvg-convert -w 512 -h 512 tkmviewer-macos.svg -o png/tkmviewer-macos-512.png

# Windows .ico and the favicon: PNG-compressed entries (Vista and later).
python3 - <<'PY'
import struct
def ico(out, sizes):
    data = [open(f"png/tkmviewer-{s}.png", "rb").read() for s in sizes]
    head = struct.pack("<HHH", 0, 1, len(sizes))
    off = 6 + 16 * len(sizes)
    dirs = b""
    for s, d in zip(sizes, data):
        dirs += struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(d), off)
        off += len(d)
    open(out, "wb").write(head + dirs + b"".join(data))
ico("tkmviewer.ico", [16, 24, 32, 48, 64, 128, 256])
ico("favicon.ico", [16, 32, 48])
PY
cp tkmviewer.svg favicon.svg

if command -v iconutil >/dev/null; then
    rm -rf tkmviewer.iconset && mkdir tkmviewer.iconset
    for s in 16 32 128 256 512; do
        rsvg-convert -w $s -h $s tkmviewer-macos.svg -o tkmviewer.iconset/icon_${s}x${s}.png
        rsvg-convert -w $((s * 2)) -h $((s * 2)) tkmviewer-macos.svg -o tkmviewer.iconset/icon_${s}x${s}@2x.png
    done
    iconutil -c icns tkmviewer.iconset -o tkmviewer.icns
    rm -rf tkmviewer.iconset
fi
