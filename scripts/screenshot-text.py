#!/usr/bin/env python3
"""Search a QEMU framebuffer screendump (P6 PPM) for a string drawn with the
rkos 8x16 font.

usage: scripts/screenshot-text.py SHOT.ppm "text" [--threshold N] [--dark-text]

Exit code 0 when the exact glyph sequence is found. This lets the QEMU tests
verify text inside a desktop window without OCR libraries: the font bitmap is
parsed from `crates/gfx/src/font.rs` and matched pixel-exactly (the DE draws
glyphs without antialiasing).

The search tries every 8x16 grid offset (0..7, 0..15), so it does not depend on
window geometry or the client padding.
"""
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
FONT_RS = ROOT / "crates/gfx/src/font.rs"
FONT_W = 8
FONT_H = 16
FONT_FIRST = 0x20


def load_font():
    # Strip `// ...` comments first: they contain hex glyph codes and would
    # shift the byte stream.
    text = re.sub(r"//[^\n]*", "", FONT_RS.read_text())
    start = text.index("FONT_8X16")
    body = text[start:]
    values = [int(v, 16) for v in re.findall(r"0x([0-9a-fA-F]{2})", body)]
    glyphs = {}
    for index in range(95):
        chunk = values[index * FONT_H:(index + 1) * FONT_H]
        if len(chunk) != FONT_H:
            raise SystemExit(f"font truncated at glyph {index}")
        glyphs[chr(FONT_FIRST + index)] = chunk
    return glyphs


def read_ppm(path):
    data = pathlib.Path(path).read_bytes()
    if not data.startswith(b"P6"):
        raise SystemExit("not a binary P6 PPM")
    pos = 2
    fields = []
    while len(fields) < 3:
        while pos < len(data) and data[pos:pos + 1].isspace():
            pos += 1
        if data[pos:pos + 1] == b"#":
            while pos < len(data) and data[pos:pos + 1] != b"\n":
                pos += 1
            continue
        start = pos
        while pos < len(data) and not data[pos:pos + 1].isspace():
            pos += 1
        fields.append(int(data[start:pos]))
    pos += 1
    width, height, maxval = fields
    if maxval != 255:
        raise SystemExit(f"unsupported maxval {maxval}")
    pixels = data[pos:pos + width * height * 3]
    if len(pixels) < width * height * 3:
        raise SystemExit("truncated PPM")
    return width, height, pixels


def bright_rows(width, height, pixels, threshold, dark_text=False):
    """Return one string of '0'/'1' per pixel row (1 = text pixel)."""
    if dark_text:
        threshold = 765 - threshold
    rows = []
    for y in range(height):
        base = y * width * 3
        row = []
        for x in range(width):
            i = base + x * 3
            r, g, b = pixels[i], pixels[i + 1], pixels[i + 2]
            bright = r + g + b >= threshold
            if dark_text:
                bright = not bright
            row.append("1" if bright else "0")
        rows.append("".join(row))
    return rows


def cell_bytes(rows, x, y):
    """16 rows of 8-bit masks for the cell at (x, y); None if out of bounds."""
    if x < 0 or y < 0 or x + FONT_W > len(rows[0]) or y + FONT_H > len(rows):
        return None
    return [int(rows[y + j][x:x + FONT_W], 2) for j in range(FONT_H)]


def find_text(rows, text, glyphs):
    width = len(rows[0])
    height = len(rows)
    target = [glyphs.get(ch) for ch in text]
    if any(g is None for g in target):
        missing = [ch for ch, g in zip(text, target) if g is None]
        raise SystemExit(f"characters not in font: {missing}")
    for off_y in range(FONT_H):
        for off_x in range(FONT_W):
            for y in range(off_y, height - FONT_H + 1, FONT_H):
                for x in range(off_x, width - FONT_W + 1, FONT_W):
                    if cell_bytes(rows, x, y) != target[0]:
                        continue
                    ok = True
                    for index, glyph in enumerate(target[1:], start=1):
                        if cell_bytes(rows, x + index * FONT_W, y) != glyph:
                            ok = False
                            break
                    if ok:
                        return x, y
    return None


def main():
    args = [a for a in sys.argv[1:] if not a.startswith("--")]
    threshold = 350
    if "--threshold" in sys.argv:
        threshold = int(sys.argv[sys.argv.index("--threshold") + 1])
    dark_text = "--dark-text" in sys.argv
    if len(args) < 2:
        raise SystemExit(__doc__)
    shot, text = args[0], args[1]
    glyphs = load_font()
    width, height, pixels = read_ppm(shot)
    rows = bright_rows(width, height, pixels, threshold, dark_text)
    found = find_text(rows, text, glyphs)
    if found is None:
        print(f"text not found: {text!r} in {shot} ({width}x{height})")
        return 1
    print(f"text found: {text!r} at {found} in {shot}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
