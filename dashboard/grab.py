#!/usr/bin/env python3
"""Grab QEMU screenshots over the HMP monitor socket into .live/screen.png."""
import os, socket, sys, time, pathlib

ROOT = pathlib.Path(__file__).resolve().parent.parent
SOCK = sys.argv[1] if len(sys.argv) > 1 else str(ROOT / "build/monitor.sock")
IV = float(sys.argv[2]) if len(sys.argv) > 2 else 1.5
OUT = ROOT / ".live"
OUT.mkdir(exist_ok=True)
PPM = OUT / "screen.ppm"
PNG = OUT / "screen.png"

def cmd(s, line):
    s.sendall((line + "\n").encode())
    time.sleep(0.25)
    try:
        s.settimeout(0.3)
        while True:
            d = s.recv(65536)
            if not d:
                break
    except socket.timeout:
        pass

def ppm_to_png(ppm: pathlib.Path, png: pathlib.Path):
    data = ppm.read_bytes()
    if not data.startswith(b"P6"):
        return False
    # parse P6 header: P6 <w> <h> <max>\n<binary>
    idx, fields = 2, []
    while len(fields) < 3:
        while idx < len(data) and data[idx:idx+1].isspace():
            idx += 1
        if data[idx:idx+1] == b"#":
            while data[idx:idx+1] not in (b"\n", b""):
                idx += 1
            continue
        start = idx
        while idx < len(data) and not data[idx:idx+1].isspace():
            idx += 1
        fields.append(int(data[start:idx]))
    idx += 1
    w, h, _ = fields
    px = data[idx:idx + w*h*3]
    if len(px) < w*h*3:
        return False
    raw = bytearray()
    for y in range(h):
        raw.append(0)
        raw += px[y*w*3:(y+1)*w*3]
    import zlib, struct
    def chunk(typ, body):
        c = typ + body
        return struct.pack(">I", len(body)) + c + struct.pack(">I", zlib.crc32(c) & 0xffffffff)
    ihdr = struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)
    png.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr)
                    + chunk(b"IDAT", zlib.compress(bytes(raw), 6)) + chunk(b"IEND", b""))
    return True

while True:
    try:
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.connect(SOCK)
        s.settimeout(2)
        while True:
            time.sleep(IV)
            if PPM.exists():
                PPM.unlink()
            cmd(s, f"screendump {PPM}")
            time.sleep(0.3)
            if PPM.exists():
                try:
                    if ppm_to_png(PPM, PNG):
                        PPM.unlink()
                except Exception:
                    pass
    except Exception:
        time.sleep(1.0)
