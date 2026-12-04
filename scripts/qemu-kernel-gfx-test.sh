#!/usr/bin/env bash
# Boot the rkos kernel ELF directly with QEMU `ramfb`, take an HMP screendump
# and prove that the framebuffer contains real graphics (not just black).
#
# usage: scripts/qemu-kernel-gfx-test.sh [--timeout SEC] [--kernel ELF]
#                                        [--out DIR] [--no-build]
#
# Artifacts (all under build/gfx/ by default):
#   serial.log        kernel UART output (includes the gfx pixel sample hash)
#   ramfb-demo.ppm    raw QEMU screendump (P6)
#   ramfb-demo.png    PNG converted with python3 stdlib only (zlib/struct)
#   qemu.log          QEMU stdout/stderr
#
# The PNG is decoded again with zlib/struct and checked for size, non-black
# ratio, bright pixels, colour variety and the green/cyan accent colours of the
# demo. Exit code 0 / "PASS" only when the surface is visibly not black.
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

KERNEL="crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel"
OUT="build/gfx"
TIMEOUT=120
DO_BUILD=1

while [ $# -gt 0 ]; do
  case "$1" in
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --kernel) KERNEL="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --no-build) DO_BUILD=0; shift ;;
    -h|--help)
      sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'
      exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

mkdir -p "$OUT"
SERIAL="$OUT/serial.log"
MON="$OUT/monitor.sock"
PPM="$OUT/ramfb-demo.ppm"
PNG="$OUT/ramfb-demo.png"
QLOG="$OUT/qemu.log"

if [ "$DO_BUILD" -eq 1 ]; then
  echo "building kernel ..."
  if ! (cd crates/kernel/kernel-boot && cargo build --release); then
    echo "FAIL: kernel build failed" >&2
    exit 1
  fi
fi
if [ ! -f "$KERNEL" ]; then
  echo "FAIL: kernel ELF missing: $KERNEL" >&2
  exit 1
fi

rm -f "$SERIAL" "$MON" "$PPM" "$PNG" "$QLOG"

echo "booting $KERNEL with -device ramfb (display none) ..."
tools/qemu \
  -M virt -cpu cortex-a57 -m "${RKOS_RAM:-4096}" \
  -display none \
  -device ramfb \
  -serial "file:$SERIAL" \
  -monitor "unix:$MON,server,nowait" \
  -no-reboot \
  -kernel "$KERNEL" \
  >"$QLOG" 2>&1 &
QPID=$!

cleanup() {
  if kill -0 "$QPID" 2>/dev/null; then
    kill "$QPID" 2>/dev/null || true
  fi
  wait "$QPID" 2>/dev/null || true
  rm -f "$MON"
}
trap cleanup EXIT INT TERM

# --- wait for the kernel to finish drawing ---------------------------------
READY=0
START=$SECONDS
while [ $((SECONDS - START)) -lt "$TIMEOUT" ]; do
  if grep -qF "gfx: demo rendered" "$SERIAL" 2>/dev/null; then
    READY=1
    break
  fi
  if grep -qF "ramfb: init failed" "$SERIAL" 2>/dev/null; then
    echo "FAIL: the ramfb driver reported an error:" >&2
    tr -d '\r' < "$SERIAL" | grep -E "ramfb:|gfx:" >&2 || true
    exit 1
  fi
  if ! kill -0 "$QPID" 2>/dev/null; then
    echo "FAIL: QEMU exited before the graphics demo was rendered" >&2
    tail -30 "$QLOG" >&2 || true
    exit 1
  fi
  sleep 0.2
done
if [ "$READY" -ne 1 ]; then
  echo "FAIL: no 'gfx: demo rendered' marker within ${TIMEOUT}s" >&2
  tr -d '\r' < "$SERIAL" | tail -30 >&2 || true
  exit 1
fi

echo "demo rendered, capturing HMP screendump ..."
sleep 0.4

# --- ask the QEMU monitor for a screendump ----------------------------------
if ! python3 - "$MON" "$PPM" <<'PY'
import pathlib
import socket
import sys
import time

monitor = pathlib.Path(sys.argv[1]).resolve()
shot = pathlib.Path(sys.argv[2]).resolve()

for _ in range(30):
    try:
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(3.0)
        sock.connect(str(monitor))
        break
    except OSError:
        time.sleep(0.2)
else:
    print("screendump: monitor socket not reachable", file=sys.stderr)
    sys.exit(1)

try:
    sock.sendall(f"screendump {shot}\n".encode())
    time.sleep(0.4)
    try:
        sock.recv(65536)
    except OSError:
        pass
finally:
    sock.close()

for _ in range(50):
    if shot.exists() and shot.stat().st_size > 64:
        print(f"screendump written: {shot} ({shot.stat().st_size} bytes)")
        sys.exit(0)
    time.sleep(0.1)

print("screendump: file did not appear", file=sys.stderr)
sys.exit(1)
PY
then
  echo "FAIL: HMP screendump failed" >&2
  tr -d '\r' < "$SERIAL" | tail -20 >&2 || true
  exit 1
fi

# --- convert to PNG and verify the pixels (stdlib only) ---------------------
python3 - "$PPM" "$PNG" "$SERIAL" <<'PY'
import pathlib
import struct
import sys
import zlib

ppm_path = pathlib.Path(sys.argv[1])
png_path = pathlib.Path(sys.argv[2])
serial_path = pathlib.Path(sys.argv[3])


def read_ppm(path):
    data = path.read_bytes()
    if not data.startswith(b"P6"):
        raise ValueError("not a binary P6 PPM")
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
        raise ValueError(f"unsupported PPM maxval {maxval}")
    pixels = data[pos:pos + width * height * 3]
    if len(pixels) < width * height * 3:
        raise ValueError("truncated PPM")
    stride = width * 3
    rows = [pixels[y * stride:(y + 1) * stride] for y in range(height)]
    return width, height, rows


def png_chunk(kind, body):
    return struct.pack(">I", len(body)) + kind + body + struct.pack(
        ">I", zlib.crc32(kind + body) & 0xFFFFFFFF
    )


def write_png(path, width, height, rows):
    raw = bytearray()
    for row in rows:
        raw.append(0)  # filter: none
        raw.extend(row)
    png = (
        b"\x89PNG\r\n\x1a\n"
        + png_chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
        + png_chunk(b"IDAT", zlib.compress(bytes(raw), 6))
        + png_chunk(b"IEND", b"")
    )
    path.write_bytes(png)


def read_png(path):
    data = path.read_bytes()
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError("not a PNG")
    pos = 8
    width = height = None
    idat = b""
    while pos + 12 <= len(data):
        (length,) = struct.unpack(">I", data[pos:pos + 4])
        kind = data[pos + 4:pos + 8]
        body = data[pos + 8:pos + 8 + length]
        pos += 12 + length
        if kind == b"IHDR":
            width, height, depth, ctype, comp, filt, interlace = struct.unpack(
                ">IIBBBBB", body
            )
            if depth != 8 or ctype != 2 or interlace != 0:
                raise ValueError("expected 8-bit RGB non-interlaced PNG")
        elif kind == b"IDAT":
            idat += body
        elif kind == b"IEND":
            break
    if width is None or height is None:
        raise ValueError("missing IHDR")
    raw = zlib.decompress(idat)

    def paeth(a, b, c):
        p = a + b - c
        pa = abs(p - a)
        pb = abs(p - b)
        pc = abs(p - c)
        if pa <= pb and pa <= pc:
            return a
        return b if pb <= pc else c

    stride = width * 3
    rows = []
    prev = bytearray(stride)
    offset = 0
    for _ in range(height):
        if offset >= len(raw):
            raise ValueError("truncated PNG data")
        ftype = raw[offset]
        offset += 1
        line = bytearray(raw[offset:offset + stride])
        offset += stride
        if ftype == 1:
            for i in range(3, stride):
                line[i] = (line[i] + line[i - 3]) & 0xFF
        elif ftype == 2:
            for i in range(stride):
                line[i] = (line[i] + prev[i]) & 0xFF
        elif ftype == 3:
            for i in range(stride):
                a = line[i - 3] if i >= 3 else 0
                line[i] = (line[i] + ((a + prev[i]) >> 1)) & 0xFF
        elif ftype == 4:
            for i in range(stride):
                a = line[i - 3] if i >= 3 else 0
                b = prev[i]
                c = prev[i - 3] if i >= 3 else 0
                line[i] = (line[i] + paeth(a, b, c)) & 0xFF
        elif ftype != 0:
            raise ValueError(f"unsupported PNG filter {ftype}")
        rows.append(bytes(line))
        prev = line
    return width, height, rows


width, height, rows = read_ppm(ppm_path)
write_png(png_path, width, height, rows)

# Decode the PNG we just wrote - this is what gets pixel-inspected.
png_w, png_h, png_rows = read_png(png_path)
if (png_w, png_h) != (width, height):
    print(f"FAIL: PNG round-trip size {png_w}x{png_h} != {width}x{height}")
    sys.exit(1)
for x, y in [(0, 0), (width // 2, height // 2), (width - 1, height - 1), (100, 700)]:
    ppm_px = rows[y][x * 3:x * 3 + 3]
    png_px = png_rows[y][x * 3:x * 3 + 3]
    if ppm_px != png_px:
        print(f"FAIL: PNG round-trip mismatch at ({x},{y})")
        sys.exit(1)

# PNG pixel statistics.
total = width * height
non_black = 0
bright = 0
green = 0
cyan = 0
sampled = {}
for y in range(height):
    row = png_rows[y]
    for x in range(width):
        i = x * 3
        r = row[i]
        g = row[i + 1]
        b = row[i + 2]
        m = r if r > g else g
        if b > m:
            m = b
        if m >= 24:
            non_black += 1
        if m >= 200:
            bright += 1
        if g >= 150 and g > r + 40 and g > b + 20:
            green += 1
        if b >= 140 and g >= 120 and r < 120:
            cyan += 1
        if (x & 3) == 0 and (y & 3) == 0:
            sampled[(r, g, b)] = sampled.get((r, g, b), 0) + 1

distinct = len(sampled)
top_color, top_count = max(sampled.items(), key=lambda item: item[1])
sampled_total = sum(sampled.values())
top_share = top_count / sampled_total

serial = serial_path.read_text(errors="replace").replace("\r", "")
serial_markers = {
    "boot OK": "rkos kernel: boot OK" in serial,
    "ramfb online": "gfx: online 1024x768" in serial,
    "demo rendered": "gfx: demo rendered" in serial,
    "no exception": "EXCEPTION:" not in serial,
}
hash_line = ""
for line in serial.splitlines():
    if "sample hash=" in line:
        hash_line = line.strip()

failures = []
if (width, height) != (1024, 768):
    failures.append(f"unexpected screendump size {width}x{height} (want 1024x768)")
if non_black / total < 0.40:
    failures.append(f"black screen: only {non_black / total:.1%} non-black pixels")
if bright / total < 0.01:
    failures.append(f"too dark: only {bright / total:.1%} bright pixels")
if distinct < 64:
    failures.append(f"too uniform: only {distinct} distinct colours")
if green / total < 0.002:
    failures.append(f"rkos green accents missing ({green} px)")
if cyan / total < 0.002:
    failures.append(f"cyan accents missing ({cyan} px)")
if top_share > 0.90:
    failures.append(f"nearly flat image ({top_share:.1%} one colour)")
for name, ok in serial_markers.items():
    if not ok:
        failures.append(f"serial marker missing: {name}")

print(f"screenshot : {png_path} ({width}x{height}, {png_path.stat().st_size} bytes)")
print(f"serial     : {serial_path}")
print(
    f"pixels     : non-black {non_black / total:.2%} ({non_black}), "
    f"bright {bright / total:.2%}, distinct colours {distinct}"
)
print(
    f"accents    : green {green / total:.2%} ({green} px), "
    f"cyan {cyan / total:.2%} ({cyan} px)"
)
print(
    f"top colour : #{top_color[0]:02x}{top_color[1]:02x}{top_color[2]:02x} "
    f"({top_share:.2%} of sampled pixels)"
)
if hash_line:
    print(f"kernel hash: {hash_line.split('sample hash=')[1]}")

if failures:
    print("")
    for failure in failures:
        print(f"FAIL: {failure}", file=sys.stderr)
    sys.exit(1)

print("")
print("RESULT: PASS - the ramfb screendump contains the rkos graphics demo")
PY
RC=$?
if [ "$RC" -ne 0 ]; then
  echo "----- serial log tail -----" >&2
  tr -d '\r' < "$SERIAL" | tail -30 >&2
  exit 1
fi

echo "PASS: real graphics visible via -device ramfb (screenshot: $PNG)"
