#!/usr/bin/env python3
"""Generate the small example wallpapers under assets/wallpapers/.

The images are deterministic, < 200 KiB each, and only need Pillow:

    python3 scripts/make-wallpapers.py

They are packaged into /etc/wallpapers by scripts/build-apps.sh.
"""

import math
import os
from PIL import Image, ImageDraw, ImageFilter

OUT = os.path.join(os.path.dirname(__file__), "..", "assets", "wallpapers")


def lerp(a, b, t):
    return tuple(round(x + (y - x) * t) for x, y in zip(a, b))


def vertical_gradient(size, top, bottom):
    width, height = size
    image = Image.new("RGB", size)
    draw = ImageDraw.Draw(image)
    for y in range(height):
        draw.line([(0, y), (width, y)], fill=lerp(top, bottom, y / max(1, height - 1)))
    return image


def berge():
    width, height = 1200, 800
    image = vertical_gradient((width, height), (28, 42, 78), (232, 150, 96))
    draw = ImageDraw.Draw(image)
    # Sun
    draw.ellipse((width * 0.62, height * 0.28, width * 0.78, height * 0.44),
                 fill=(255, 214, 140))
    # Mountain ranges, back to front.
    ranges = [
        (0.55, (74, 86, 118), 0.42),
        (0.68, (54, 64, 92), 0.34),
        (0.82, (34, 40, 60), 0.28),
    ]
    for base, color, amplitude in ranges:
        points = [(0, height)]
        steps = 24
        for i in range(steps + 1):
            x = width * i / steps
            y = height * base - math.sin(i * 0.9) * height * amplitude * 0.22
            points.append((x, y))
        points.append((width, height))
        draw.polygon(points, fill=color)
    image = image.filter(ImageFilter.GaussianBlur(0.4))
    image.save(os.path.join(OUT, "berge.png"), optimize=True)


def sonnenuntergang():
    width, height = 1600, 1000
    image = vertical_gradient((width, height), (24, 20, 58), (255, 122, 76))
    draw = ImageDraw.Draw(image)
    for i in range(5):
        y = height * (0.55 + i * 0.07)
        shade = lerp((255, 180, 110), (120, 40, 90), i / 4)
        draw.ellipse((-width * 0.3, y, width * 1.3, y + height * 0.18), fill=shade)
    # A thin horizon and a few stars.
    draw.line([(0, height * 0.62), (width, height * 0.62)], fill=(20, 16, 40), width=3)
    for i in range(70):
        x = (i * 977) % width
        y = (i * 613) % int(height * 0.5)
        r = 1 + (i % 3)
        draw.ellipse((x, y, x + r, y + r), fill=(255, 244, 214))
    image = image.filter(ImageFilter.GaussianBlur(0.5))
    image.save(os.path.join(OUT, "sonnenuntergang.png"), optimize=True)


def raster():
    size = 800
    image = Image.new("RGB", (size, size), (18, 20, 26))
    draw = ImageDraw.Draw(image)
    for i in range(0, size, 40):
        color = (40, 44, 56) if (i // 40) % 2 else (30, 33, 43)
        draw.line([(i, 0), (i, size)], fill=color)
        draw.line([(0, i), (size, i)], fill=color)
    for radius in (120, 200, 280, 360):
        color = (124, 108, 245) if radius % 240 == 0 else (79, 156, 249)
        box = (size // 2 - radius, size // 2 - radius,
               size // 2 + radius, size // 2 + radius)
        draw.ellipse(box, outline=color, width=3)
    draw.ellipse((size // 2 - 10, size // 2 - 10, size // 2 + 10, size // 2 + 10),
                 fill=(230, 230, 233))
    image.save(os.path.join(OUT, "raster.png"), optimize=True)


def wald():
    width, height = 1024, 640
    image = vertical_gradient((width, height), (12, 34, 28), (118, 168, 120))
    draw = ImageDraw.Draw(image)
    # Layers of fir silhouettes.
    for layer in range(3):
        color = lerp((18, 46, 34), (8, 22, 18), layer / 2)
        step = 90 - layer * 18
        offset = layer * 23
        for x in range(-step, width + step, step):
            base = height * (0.55 + layer * 0.12)
            top = base - height * (0.26 - layer * 0.04)
            draw.polygon([(x + offset, base), (x + offset + step * 0.5, top),
                          (x + offset + step, base)], fill=color)
    image.save(os.path.join(OUT, "wald.jpg"), "JPEG", quality=86, optimize=True)


def main():
    os.makedirs(OUT, exist_ok=True)
    berge()
    sonnenuntergang()
    raster()
    wald()
    for name in sorted(os.listdir(OUT)):
        path = os.path.join(OUT, name)
        print(f"{name}: {os.path.getsize(path) / 1024:.1f} KiB")


if __name__ == "__main__":
    main()
