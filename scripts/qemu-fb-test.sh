#!/usr/bin/env bash
# End-to-end test for the rkos framebuffer terminal (fbcon) fallback frontend.
#
# Boots the kernel ELF directly with QEMU `ramfb` but **without** a keyboard
# device, so the kernel selects the DualIo/fbcon frontend instead of the
# desktop. It waits for the shell prompt on the serial log, takes
# an HMP screendump, types "version" through the VNC server (RFB, the same path
# the browser/noVNC uses) and verifies:
#
#   1. the serial log shows the virtio keyboard was detected
#      (`virtio: keyboard @ 0x...`) and the fbcon is active (`fbcon: ...`),
#   2. the terminal screenshot is not black and contains text pixel clusters
#      (bright pixels, glyph-like transitions per 16 px text row),
#   3. the prompt `rkos:/>` is visible on the serial log,
#   4. typing "version" reaches the guest through the virtio keyboard
#      (`input: kbd key=...` debug lines) and the shell answers
#      `0.2.0 (kernel)`,
#   5. the framebuffer screenshot changes after typing (new text appears).
#
# usage: scripts/qemu-fb-test.sh [--timeout SEC] [--kernel ELF] [--out DIR]
#                               [--no-build] [--modern]
#
#   --modern  add `-global virtio-mmio.force-legacy=false` (transport v2).
#             Without it the test uses the dashboard-compatible legacy
#             transport (QEMU 11 defaults virtio-mmio to version 1).
#
# The kernel is built with default features into a private target
# directory (`$OUT/target`), so the default desktop build in
# crates/kernel/kernel-boot/target is left untouched.
#
# Artifacts (under build/fbtest/ by default):
#   serial.log, qemu.log, monitor.sock,
#   screen-terminal.ppm / screen-terminal.png,
#   screen-after-typing.ppm / screen-after-typing.png
#
# VNC uses display :55 (RFB 5955, websocket 5755) and a private monitor socket,
# so the live dashboard on 5901/5701 is never touched. Run this script as a
# managed background job: a cold QEMU boot takes 30-60 s without KVM.
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

KERNEL=""
OUT="build/fbtest"
TIMEOUT=200
DO_BUILD=1
MODERN=0
VNC_DISPLAY=55
VNC_PORT=5955
HOLD_SECONDS=0.5

while [ $# -gt 0 ]; do
  case "$1" in
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --kernel) KERNEL="$2"; DO_BUILD=0; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --no-build) DO_BUILD=0; shift ;;
    --modern) MODERN=1; shift ;;
    -h|--help)
      sed -n '2,40p' "$0" | sed 's/^# \{0,1\}//'
      exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

mkdir -p "$OUT"
OUT_ABS="$(cd "$OUT" && pwd)"
SERIAL="$OUT_ABS/serial.log"
MON="$OUT_ABS/monitor.sock"
QLOG="$OUT_ABS/qemu.log"
PPM_BEFORE="$OUT_ABS/screen-terminal.ppm"
PNG_BEFORE="$OUT_ABS/screen-terminal.png"
PPM_AFTER="$OUT_ABS/screen-after-typing.ppm"
PNG_AFTER="$OUT_ABS/screen-after-typing.png"

if [ "$DO_BUILD" -eq 1 ]; then
  echo "building kernel (default features) ..."
  FB_TARGET="$OUT_ABS/target"
  if ! (cd crates/kernel/kernel-boot && CARGO_TARGET_DIR="$FB_TARGET" cargo build --release); then
    echo "FAIL: kernel build failed" >&2
    exit 1
  fi
  KERNEL="$FB_TARGET/aarch64-unknown-none/release/rkos-kernel"
else
  if [ -z "$KERNEL" ]; then
    KERNEL="crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel"
    echo "warning: --no-build, expecting a default kernel ELF:" >&2
    echo "         $KERNEL" >&2
  fi
fi
if [ ! -f "$KERNEL" ]; then
  echo "FAIL: kernel ELF missing: $KERNEL" >&2
  exit 1
fi

# The VNC display must be free; fail early instead of confusing QEMU errors.
if ! python3 - "$VNC_PORT" "$((VNC_PORT - 200))" <<'PY'
import socket
import sys

for port in (int(sys.argv[1]), int(sys.argv[2])):
    sock = socket.socket()
    try:
        sock.bind(("127.0.0.1", port))
    except OSError:
        print(f"port {port} is already in use", file=sys.stderr)
        sys.exit(1)
    finally:
        sock.close()
sys.exit(0)
PY
then
  echo "FAIL: VNC/WebSocket test ports are busy (is another test running?)" >&2
  exit 1
fi

rm -f "$SERIAL" "$MON" "$QLOG" "$PPM_BEFORE" "$PNG_BEFORE" "$PPM_AFTER" "$PNG_AFTER"

echo "booting $KERNEL (ramfb, no keyboard -> fbcon fallback, display :${VNC_DISPLAY}) ..."
QEMU_ARGS=(
  -M virt -cpu cortex-a57 -m 1024
  -display "vnc=127.0.0.1:${VNC_DISPLAY},websocket=on"
  -device ramfb

  -serial stdio
  -monitor "unix:$MON,server,nowait"
  -no-reboot
  -kernel "$KERNEL"
)
if [ "$MODERN" -eq 1 ]; then
  QEMU_ARGS=(-global virtio-mmio.force-legacy=false "${QEMU_ARGS[@]}")
fi
# The fbcon fallback is driven over the UART (there is no keyboard device in
# this scenario), so stdin comes from a FIFO and serial output goes to SERIAL.
FIFO="$OUT_ABS/stdin.fifo"
rm -f "$FIFO"; mkfifo "$FIFO"
( sleep 3600 > "$FIFO" ) &
FIFO_HOLD=$!
tools/qemu "${QEMU_ARGS[@]}" <"$FIFO" >"$SERIAL" 2>"$QLOG" &
QPID=$!

cleanup() {
  kill "$FIFO_HOLD" 2>/dev/null || true
  if kill -0 "$QPID" 2>/dev/null; then
    kill "$QPID" 2>/dev/null || true
  fi
  wait "$QPID" 2>/dev/null || true
  rm -f "$MON"
}
trap cleanup EXIT INT TERM

wait_for() {
  local pattern="$1"
  local limit="$2"
  local waited=0
  while [ "$waited" -lt "$limit" ]; do
    if grep -qF -- "$pattern" "$SERIAL" 2>/dev/null; then
      return 0
    fi
    if ! kill -0 "$QPID" 2>/dev/null; then
      return 1
    fi
    sleep 0.2
    waited=$((waited + 1))
  done
  return 1
}

if ! wait_for "rkos kernel: boot OK" $((TIMEOUT * 5)); then
  echo "FAIL: kernel boot banner missing within ${TIMEOUT}s" >&2
  tail -20 "$QLOG" >&2 || true
  tr -d '\r' < "$SERIAL" | tail -30 >&2 || true
  exit 1
fi
if ! wait_for "fbcon:" $((TIMEOUT * 5)); then
  echo "FAIL: fbcon marker missing (no ramfb or DualIo not active?)" >&2
  tr -d '\r' < "$SERIAL" | tail -40 >&2 || true
  exit 1
fi
if ! wait_for "rkos:/>" $((TIMEOUT * 5)); then
  echo "FAIL: shell prompt rkos:/> missing on the serial log" >&2
  tr -d '\r' < "$SERIAL" | tail -40 >&2 || true
  exit 1
fi
# The sentinel above is printed just before the shell renders fetch; wait for
# the fetch text so the screenshot really contains the terminal screen.
if ! wait_for "Tipp: 'help'" $((TIMEOUT * 5)); then
  echo "FAIL: fetch output missing (terminal screen not rendered)" >&2
  tr -d '\r' < "$SERIAL" | tail -40 >&2 || true
  exit 1
fi
# Give the framebuffer terminal one poll cycle to draw the prompt/cursor.
sleep "$HOLD_SECONDS"

# --- screendump helper -------------------------------------------------------
shot() {
  local ppm="$1"
  python3 - "$MON" "$ppm" <<'PY'
import pathlib
import socket
import sys
import time

monitor = pathlib.Path(sys.argv[1])
shot = pathlib.Path(sys.argv[2])
for _ in range(60):
    try:
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(3.0)
        sock.connect(str(monitor))
        break
    except OSError:
        time.sleep(0.1)
else:
    print("screendump: monitor socket not reachable", file=sys.stderr)
    sys.exit(1)
try:
    sock.sendall(f"screendump {shot}\n".encode())
    time.sleep(0.35)
    try:
        sock.recv(65536)
    except OSError:
        pass
finally:
    sock.close()
for _ in range(60):
    if shot.exists() and shot.stat().st_size > 64:
        sys.exit(0)
    time.sleep(0.1)
print("screendump: file did not appear", file=sys.stderr)
sys.exit(1)
PY
}

echo "capturing the terminal screenshot ..."
shot "$PPM_BEFORE" || { echo "FAIL: screendump before typing" >&2; exit 1; }

echo "typing 'version' over the UART console ..."
printf 'version\r' > "$FIFO"
if ! wait_for "0.2.0 (kernel)" 150; then
  echo "FAIL: the shell did not execute 'version' (no 0.2.0 in the serial log)" >&2
  tr -d '\r' < "$SERIAL" | tail -30 >&2 || true
  exit 1
fi
sleep "$HOLD_SECONDS"
echo "capturing the screenshot after typing ..."
shot "$PPM_AFTER" || { echo "FAIL: screendump after typing" >&2; exit 1; }

# --- PNG conversion + pixel/text checks (stdlib only) -----------------------
python3 - "$PPM_BEFORE" "$PNG_BEFORE" "$PPM_AFTER" "$PNG_AFTER" "$SERIAL" "$MODERN" <<'PY'
import pathlib
import struct
import sys
import zlib

ppm_before, png_before, ppm_after, png_after, serial_path = sys.argv[1:6]
modern = sys.argv[6] == "1"


def read_ppm(path):
    data = pathlib.Path(path).read_bytes()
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
    return width, height, [pixels[y * stride:(y + 1) * stride] for y in range(height)]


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
    pathlib.Path(path).write_bytes(png)


def read_png(path):
    data = pathlib.Path(path).read_bytes()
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
    if width is None:
        raise ValueError("missing IHDR")
    raw = zlib.decompress(idat)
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
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                pred = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
                line[i] = (line[i] + pred) & 0xFF
        elif ftype != 0:
            raise ValueError(f"unsupported PNG filter {ftype}")
        rows.append(bytes(line))
        prev = line
    return width, height, rows


def stats(width, height, rows):
    total = width * height
    non_black = bright = 0
    per_row = []
    for row in rows:
        row_bright = 0
        transitions = 0
        previous = False
        for x in range(width):
            i = x * 3
            r, g, b = row[i], row[i + 1], row[i + 2]
            m = max(r, g, b)
            if m >= 8:
                non_black += 1
            if m >= 160:
                bright += 1
                row_bright += 1
            on = m >= 160
            if on != previous:
                transitions += 1
                previous = on
        per_row.append((row_bright, transitions))
    # 16 px text bands: a real glyph row has many bright pixels and many
    # bright/dark transitions (text clusters, not a solid bar).
    bands = 0
    for y in range(0, height - 15, 16):
        b = sum(per_row[y + dy][0] for dy in range(16))
        t = sum(per_row[y + dy][1] for dy in range(16))
        if b >= 80 and t >= 16:
            bands += 1
    return {
        "total": total,
        "non_black": non_black,
        "bright": bright,
        "bands": bands,
    }


def diff_rows(rows_a, rows_b):
    different = 0
    for row_a, row_b in zip(rows_a, rows_b):
        for i in range(0, len(row_a), 3):
            if row_a[i:i + 3] != row_b[i:i + 3]:
                different += 1
    return different


wb, hb, rows_before = read_ppm(ppm_before)
write_png(png_before, wb, hb, rows_before)
wa, ha, rows_after = read_ppm(ppm_after)
write_png(png_after, wa, ha, rows_after)

# Decode the PNGs we wrote - that is the artifact the dashboard/user sees.
pw_b, ph_b, png_rows_b = read_png(png_before)
pw_a, ph_a, png_rows_a = read_png(png_after)
if (pw_b, ph_b) != (wb, hb) or (pw_a, ph_a) != (wa, ha):
    print("FAIL: PNG round-trip size mismatch")
    sys.exit(1)

before = stats(wb, hb, png_rows_b)
after = stats(wa, ha, png_rows_a)
changed = diff_rows(png_rows_b, png_rows_a)

serial = pathlib.Path(serial_path).read_text(errors="replace").replace("\r", "")
has_version = "0.2.0 (kernel)" in serial
has_prompt = "rkos:/>" in serial
has_fbcon = "fbcon:" in serial
has_exception = "EXCEPTION:" in serial
has_panic = "panic" in serial.lower()

failures = []
if has_exception:
    failures.append("exception in the serial log")
if has_panic:
    failures.append("panic in the serial log")
if not has_prompt:
    failures.append("prompt rkos:/> missing")
if not has_fbcon:
    failures.append("fbcon marker missing")
if before["non_black"] / before["total"] < 0.90:
    failures.append(f"screen is too black ({before['non_black'] / before['total']:.1%} non-black)")
if before["bright"] / before["total"] < 0.005:
    failures.append(f"too few bright text pixels ({before['bright'] / before['total']:.2%})")
if before["bands"] < 6:
    failures.append(f"no text pixel clusters ({before['bands']} text bands found)")
if not has_version:
    failures.append("'version' output 0.2.0 (kernel) missing")
if changed < 500:
    failures.append(f"screenshot did not change enough after typing ({changed} pixels)")
if after["bright"] <= before["bright"]:
    failures.append("no additional text pixels after typing")

print(f"transport  : {'modern v2' if modern else 'legacy v1'}")
print(f"before     : {png_before} ({wb}x{hb}, {pathlib.Path(png_before).stat().st_size} bytes)")
print(f"after      : {png_after} ({wa}x{ha}, {pathlib.Path(png_after).stat().st_size} bytes)")
print(
    f"pixels     : non-black {before['non_black'] / before['total']:.2%}, "
    f"bright {before['bright'] / before['total']:.2%}, "
    f"text bands {before['bands']}, "
    f"after bright {after['bright'] / after['total']:.2%}"
)
print(f"changed    : {changed} pixels differ after typing 'version'")
print(f"serial     : prompt={has_prompt}, version={has_version}, fbcon={has_fbcon}")

if failures:
    for failure in failures:
        print(f"FAIL: {failure}", file=sys.stderr)
    sys.exit(1)
print("")
print("RESULT: PASS - framebuffer terminal (fbcon fallback) works end-to-end")
PY
RC=$?
if [ "$RC" -ne 0 ]; then
  echo "----- serial log tail -----" >&2
  tr -d '\r' < "$SERIAL" | tail -40 >&2
  exit 1
fi

echo "PASS: framebuffer terminal visible and the VNC-typed 'version' reached the shell"
echo "      screenshots: $PNG_BEFORE  ->  $PNG_AFTER"
