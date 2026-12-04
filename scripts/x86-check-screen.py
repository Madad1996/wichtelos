#!/usr/bin/env python3
"""Sanity-check a QEMU screendump PPM of the rkos M1 screen.

usage: scripts/x86-check-screen.py <screen.ppm> [--min-colors N]

Fails when the image is blank/uniform or too small. It does not OCR; the
serial log is the source of truth for the text, this check proves that the
kernel actually wrote a non-trivial framebuffer image.
"""

import sys


def read_ppm(path: str):
    with open(path, "rb") as handle:
        magic = handle.readline().strip()
        if magic != b"P6":
            raise SystemExit(f"x86-check-screen: {path} is not a binary PPM (P6)")
        line = handle.readline()
        while line.startswith(b"#"):
            line = handle.readline()
        width, height = map(int, line.split())
        maxval = int(handle.readline())
        if maxval != 255:
            raise SystemExit(f"x86-check-screen: unsupported maxval {maxval}")
        data = handle.read(width * height * 3)
    if len(data) != width * height * 3:
        raise SystemExit("x86-check-screen: truncated PPM data")
    return width, height, data


def main() -> int:
    if len(sys.argv) < 2:
        print("usage: x86-check-screen.py <screen.ppm> [--min-colors N]", file=sys.stderr)
        return 2
    min_colors = 20
    if "--min-colors" in sys.argv:
        min_colors = int(sys.argv[sys.argv.index("--min-colors") + 1])

    width, height, data = read_ppm(sys.argv[1])
    colors = set()
    bright = 0
    for i in range(0, len(data), 3):
        rgb = (data[i], data[i + 1], data[i + 2])
        colors.add(rgb)
        if max(rgb) > 80:
            bright += 1
    pixels = width * height
    bright_ratio = bright / pixels if pixels else 0.0
    print(
        f"screen: {width}x{height}, {len(colors)} colours, "
        f"{bright_ratio * 100:.1f}% bright pixels"
    )
    if len(colors) < min_colors:
        print(f"x86-check-screen: too few colours (<{min_colors}); blank screen?", file=sys.stderr)
        return 1
    if bright_ratio < 0.02:
        print("x86-check-screen: almost no bright pixels; screen looks black?", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
