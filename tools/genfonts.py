#!/usr/bin/env python3
"""Генерирует монохромные bitmap-атласы шрифтов для pizd OS.

Формат FNT2 (little-endian):
    u32 magic 'FNT2'
    u16 cell_h        высота ячейки (строк)
    u16 baseline      расстояние от верха ячейки до базовой линии
    u16 max_w         ширина ячейки (байт альфы на строку)
    u16 count         число глифов
    u32 stride        = max_w
    count * (u32 codepoint, u16 advance, u16 reserved)
    count * (cell_h * stride) байт альфы (0..255), построчно

Источники (лицензии SIL OFL 1.1):
    Inter            — /usr/share/fonts/inter/Inter.ttc
    Noto Sans Mono   — /usr/share/fonts/noto/NotoSansMono-Regular.ttf
Атласы — производные растровые представления, а не сами шрифтовые файлы.
"""
import struct
import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

INTER = "/usr/share/fonts/inter/Inter.ttc"
MONO = "/usr/share/fonts/noto/NotoSansMono-Regular.ttf"

FULL = (
    list(range(0x20, 0x7F))
    + [0x0401, 0x0451]
    + list(range(0x0410, 0x0450))
    + [0x00AB, 0x00BB, 0x2013, 0x2014, 0x2026, 0x00B7, 0x00B0, 0x2022]
)
DISPLAY = (
    list(range(0x20, 0x7F))
    + [0x0401]
    + list(range(0x0410, 0x0430))
    + [0x00AB, 0x00BB, 0x2013, 0x2014, 0x2026, 0x2022]
)

FONTS = [
    ("mono13", MONO, 0, 13, FULL),
    ("mono16", MONO, 0, 16, FULL),
    ("sans18", INTER, 0, 18, FULL),
    ("sans22", INTER, 0, 22, FULL),
    ("sans30", INTER, 0, 30, FULL),
    ("display64", INTER, 0, 64, DISPLAY),
]


def build(path, index, size, charset):
    # Таблица глифов ищется бинарным поиском, поэтому порядок обязан быть
    # строго возрастающим и без повторов.
    charset = sorted(set(charset))
    font = ImageFont.truetype(path, size, index=index)
    ascent, descent = font.getmetrics()
    cell_h = ascent + descent
    if cell_h <= 0:
        raise SystemExit(f"bad metrics for {path}")

    glyphs = []
    max_w = 1
    for cp in charset:
        ch = chr(cp)
        adv = max(1, round(font.getlength(ch)))
        bbox = font.getbbox(ch, anchor="la")
        width = max(adv, bbox[2] if bbox else 0)
        max_w = max(max_w, width)
        glyphs.append((cp, adv, ch))

    # Небольшой запас справа, чтобы антиалиасинг не обрезался.
    max_w = min(max_w + 1, size * 2)

    images = []
    for cp, adv, ch in glyphs:
        img = Image.new("L", (max_w, cell_h), 0)
        draw = ImageDraw.Draw(img)
        draw.text((0, 0), ch, font=font, fill=255, anchor="la")
        images.append(img)

    out = bytearray()
    out += struct.pack("<IHHHHI", 0x32544E46, cell_h, ascent, max_w, len(glyphs), max_w)
    for cp, adv, _ in glyphs:
        out += struct.pack("<IHH", cp, adv, 0)
    for img in images:
        out += img.tobytes()
    return bytes(out)


def main():
    outdir = Path(sys.argv[1] if len(sys.argv) > 1 else "build/fonts")
    outdir.mkdir(parents=True, exist_ok=True)
    for name, path, index, size, charset in FONTS:
        data = build(path, index, size, charset)
        target = outdir / f"{name}.fnt"
        target.write_bytes(data)
        print(f"{target}: {len(data)} bytes, {len(charset)} glyphs")


if __name__ == "__main__":
    main()
