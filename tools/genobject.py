#!/usr/bin/env python3
"""Generates the precomputed halftone object used by the pizd OS hub.

The object is a dithered sphere with a side light, a terminator and a few
deterministic craters. Output is a 600x600 byte mask:
    0 = background (skip)
    1 = muted dot
    2 = secondary dot
    3 = strong dot
This is a cached raster asset: the desktop must not regenerate noise per frame.
"""
import math
import struct
import sys
from pathlib import Path

SIZE = 600
R = 300
CX = 300
CY = 300

BAYER = [
    [0, 8, 2, 10],
    [12, 4, 14, 6],
    [3, 11, 1, 9],
    [15, 7, 13, 5],
]

# (x, y, radius, strength) in normalized sphere coordinates, deterministic.
CRATERS = [
    (-0.32, -0.10, 0.10, -0.10),
    (-0.10, 0.22, 0.07, -0.08),
    (0.18, -0.28, 0.08, 0.07),
    (0.05, 0.05, 0.05, -0.05),
    (-0.45, 0.35, 0.06, -0.06),
]


def shade(dx, dy):
    nx = dx / R
    ny = dy / R
    d2 = dx * dx + dy * dy
    if d2 > R * R:
        return 0
    d = math.sqrt(d2)
    radial = d / R
    light = 0.70 - 0.40 * nx + 0.22 * (-ny)
    light *= 1.0 - radial ** 3 * 0.6
    # Craters: a shallow bowl plus a bright rim on the lit side.
    for (cx, cy, cr, strength) in CRATERS:
        cdx = nx - cx
        cdy = ny - cy
        cd = math.sqrt(cdx * cdx + cdy * cdy)
        if cd < cr:
            light += strength * (1.0 - cd / cr)
        elif cd < cr * 1.25:
            light -= strength * 0.5 * (1.0 - (cd - cr) / (cr * 0.25))
    if radial > 0.93:
        light *= (1.0 - radial) / 0.07
    v = max(0.0, min(1.0, light)) * 255.0
    return int(v)


def build():
    out = bytearray(SIZE * SIZE)
    for y in range(SIZE):
        for x in range(SIZE):
            v = shade(x - CX, y - CY)
            if v == 0:
                continue
            threshold = BAYER[y & 3][x & 3] * 16
            if v <= threshold:
                continue
            if v > 175:
                c = 3
            elif v > 90:
                c = 2
            else:
                c = 1
            out[y * SIZE + x] = c
            if v > 215:
                if x + 1 < SIZE:
                    out[y * SIZE + x + 1] = 3
                if y + 1 < SIZE:
                    out[(y + 1) * SIZE + x] = 3
                if x + 1 < SIZE and y + 1 < SIZE:
                    out[(y + 1) * SIZE + x + 1] = 3
    return bytes(out)


def main():
    outdir = Path(sys.argv[1] if len(sys.argv) > 1 else "build/assets")
    outdir.mkdir(parents=True, exist_ok=True)
    data = build()
    (outdir / "object600.bin").write_bytes(data)
    print(f"{outdir / 'object600.bin'}: {len(data)} bytes")

    # Optional PNG preview for design review.
    try:
        from PIL import Image
    except ImportError:
        return
    img = Image.new("L", (SIZE, SIZE), 0)
    px = img.load()
    for y in range(SIZE):
        for x in range(SIZE):
            c = data[y * SIZE + x]
            px[x, y] = {0: 0, 1: 90, 2: 170, 3: 255}[c]
    img.save(outdir / "object600_preview.png")


if __name__ == "__main__":
    main()
