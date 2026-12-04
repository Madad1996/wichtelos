#!/usr/bin/env bash
# End-to-end test for the rkos virtio-tablet (mouse) driver and the compositor.
#
# Boots the desktop kernel with QEMU `ramfb`, `virtio-keyboard-device` and
# `virtio-tablet-device`, takes HMP screendumps and injects absolute pointer
# motion + clicks over the VNC server (RFB `PointerEvent`, message type 5).
# It verifies:
#
#   1. the tablet is found as the *second* virtio-input device
#      (`virtio: mouse name "QEMU Virtio Tablet"`) and the desktop reports
#      `desktop: virtio-tablet ready (abs 0..32767)`,
#   2. the compositor is active (`desktop: compositor 1024x768 ...`) and emits
#      `desktop: fps=... present_kb=...` statistics,
#   3. cursor motion reaches the driver (`input: mouse move ...`) and changes
#      the framebuffer (the DE draws the pointer),
#   4. a phase of *pure mouse motion* stays far below one full frame
#      (3072 KiB): every `present_kb` in that phase is small (flicker metric),
#   5. the start menu opens with a click on the `rkos` logo and clicking its
#      entries Terminal/Sysinfo/Dateien/GameBoy opens windows
#      (`desktop: ... Launcher` or `app: ...elf geladen`),
#   6. the keyboard still delivers keys while the tablet owns the second ring.
#
# usage: scripts/qemu-mouse-test.sh [--timeout SEC] [--kernel ELF]
#                                   [--out DIR] [--no-build]
#
# Artifacts (under build/mousetest/ by default):
#   serial.log, qemu.log, screen-before.ppm/png, screen-after-move.ppm/png,
#   screen-after-flicker.ppm, screen-after-launchers.ppm/png
#
# VNC display :9 (RFB 5909, websocket 5709) and a private monitor socket
# (build/mouse-mon.sock), so the live dashboard on 5901/5701 is not touched.
# Run this script as a managed background job: a cold QEMU boot takes 30-60 s
# without KVM.
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

KERNEL=""
OUT="build/mousetest"
TIMEOUT=240
DO_BUILD=1
# Overridable so parallel test runs do not fight over the same ports.
VNC_DISPLAY="${VNC_DISPLAY:-9}"
VNC_PORT="${VNC_PORT:-5909}"
WS_PORT="${WS_PORT:-5709}"
HOLD_SECONDS=1.0
# Full 1024x768 XRGB8888 frame; a full present copies this many KiB.
FULL_FRAME_KB=3072
# The `rkos` logo is the start button; the start menu panel is 200px wide,
# 24px per row, 26px header, 6px padding, anchored 6px above the 30px taskbar.
# The row positions are derived from the kernel's launcher list, so adding an
# entry (as with the editor) keeps this test in sync automatically.
LAUNCHER_COUNT=6
MENU_HEIGHT=$((26 + LAUNCHER_COUNT * 24 + 12))
MENU_TOP=$((768 - 30 - 6 - MENU_HEIGHT))
START_X=$((8 + 41 / 2 + 4))   # centre of the `rkos` start button
START_Y=$((768 - 30 + 15))
MENU_X=108

while [ $# -gt 0 ]; do
  case "$1" in
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --kernel) KERNEL="$2"; DO_BUILD=0; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --no-build) DO_BUILD=0; shift ;;
    -h|--help)
      sed -n '2,45p' "$0" | sed 's/^# \{0,1\}//'
      exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

mkdir -p "$OUT"
OUT_ABS="$(cd "$OUT" && pwd)"
SERIAL="$OUT_ABS/serial.log"
# Per-run monitor socket, so parallel test runs (different --out) never fight.
MON="$OUT_ABS/monitor.sock"
QLOG="$OUT_ABS/qemu.log"

if [ "$DO_BUILD" -eq 1 ]; then
  echo "building desktop kernel (mouse + compositor) ..."
  MOUSE_TARGET="$OUT_ABS/target"
  if ! (cd crates/kernel/kernel-boot && CARGO_TARGET_DIR="$MOUSE_TARGET" cargo build --release); then
    echo "FAIL: kernel build failed" >&2
    exit 1
  fi
  KERNEL="$MOUSE_TARGET/aarch64-unknown-none/release/rkos-kernel"
else
  if [ -z "$KERNEL" ]; then
    KERNEL="crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel"
    echo "warning: --no-build, using $KERNEL" >&2
  fi
fi
if [ ! -f "$KERNEL" ]; then
  echo "FAIL: kernel ELF missing: $KERNEL" >&2
  exit 1
fi

# The VNC/websocket ports must be free; fail early instead of confusing QEMU errors.
if ! python3 - "$VNC_PORT" "$WS_PORT" <<'PY'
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

rm -f "$SERIAL" "$QLOG" "$MON"
rm -f "$OUT_ABS"/screen-*.ppm "$OUT_ABS"/screen-*.png

echo "booting $KERNEL (ramfb + virtio-keyboard + virtio-tablet, display :${VNC_DISPLAY}) ..."
tools/qemu \
  -M virt -cpu cortex-a57 -m 1024 \
  -display "vnc=127.0.0.1:${VNC_DISPLAY},websocket=on" \
  -device ramfb \
  -device virtio-keyboard-device \
  -device virtio-tablet-device \
  -serial "file:$SERIAL" \
  -monitor "unix:$MON,server,nowait" \
  -no-reboot \
  -kernel "$KERNEL" >"$QLOG" 2>&1 &
QPID=$!

cleanup() {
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
    if grep -aqF -- "$pattern" "$SERIAL" 2>/dev/null; then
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

wait_for_ere() {
  local pattern="$1"
  local limit="$2"
  local waited=0
  while [ "$waited" -lt "$limit" ]; do
    if grep -aqE -- "$pattern" "$SERIAL" 2>/dev/null; then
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

stats_count() {
  tr -d '\r\000' < "$SERIAL" 2>/dev/null | grep -ac "^desktop: fps=" || true
}

last_stat() {
  tr -d '\r\000' < "$SERIAL" 2>/dev/null | grep -a "^desktop: fps=" | tail -1
}

if ! wait_for "rkos kernel: boot OK" $((TIMEOUT * 5)); then
  echo "FAIL: kernel boot banner missing within ${TIMEOUT}s" >&2
  tail -20 "$QLOG" >&2 || true
  tr -d '\r' < "$SERIAL" | tail -30 >&2 || true
  exit 1
fi
if ! wait_for "desktop: virtio-tablet ready" $((TIMEOUT * 5)); then
  echo "FAIL: desktop did not report the virtio-tablet (driver not integrated?)" >&2
  tr -d '\r' < "$SERIAL" | tail -40 >&2 || true
  exit 1
fi
if ! wait_for "desktop: terminal window open" $((TIMEOUT * 5)); then
  echo "FAIL: desktop window did not open" >&2
  tr -d '\r' < "$SERIAL" | tail -40 >&2 || true
  exit 1
fi
# Compositing lives in rkos-de now; the DE owns the backbuffer and the
# kernel only calls `Desktop::render_present` and logs the returned bytes.
if ! wait_for "de: compositor 1024x768" $((TIMEOUT * 5)); then
  echo "FAIL: DE compositor init line missing (rkos-de render_present?)" >&2
  tr -d '\r' < "$SERIAL" | tail -40 >&2 || true
  exit 1
fi
if ! wait_for "de: first frame (full) presented" $((TIMEOUT * 5)); then
  echo "FAIL: DE never presented its first frame" >&2
  tr -d '\r' < "$SERIAL" | tail -40 >&2 || true
  exit 1
fi
if ! wait_for "desktop: fps=" $((TIMEOUT * 5)); then
  echo "FAIL: no 'desktop: fps=... present_kb=...' line appeared" >&2
  tr -d '\r' < "$SERIAL" | tail -40 >&2 || true
  exit 1
fi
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

# --- RFB pointer injection ---------------------------------------------------
# Message type 5 (PointerEvent): button-mask u8, x u16, y u16. The client also
# sends SetEncodings (Raw + QEMU's PointerTypeChange pseudo-encoding, -257):
# QEMU recalculates its absolute/relative pointer mode when it processes
# SetEncodings. Without any SetEncodings it sends positions as *relative*
# deltas, which a virtio-tablet (EV_ABS only) cannot use.
#
# Modes:
#   moves                 three absolute positions (cursor-follow check)
#   flicker               24 positions over ~13 s, no buttons (flicker metric)
#   click X Y             move to (X, Y), press, release (launcher window)
#   doubleclick X Y       two quick clicks (title bar restore/maximize)
#   drag X1 Y1 X2 Y2      press at (X1,Y1), move in steps, release (drag/resize)
rfb_pointer() {
  local mode="$1"
  shift || true
  python3 - "$VNC_PORT" "$mode" "$@" <<'PY'
import socket
import struct
import sys
import time

port = int(sys.argv[1])
mode = sys.argv[2]
args = sys.argv[3:]


def recv_exact(s, n):
    buf = b""
    while len(buf) < n:
        chunk = s.recv(n - len(buf))
        if not chunk:
            raise ConnectionError("connection closed")
        buf += chunk
    return buf


s = socket.create_connection(("127.0.0.1", port), timeout=5)
s.settimeout(5)
banner = recv_exact(s, 12)
if not banner.startswith(b"RFB "):
    raise SystemExit(f"not an RFB server: {banner!r}")
s.sendall(b"RFB 003.008\n")
n_types = recv_exact(s, 1)[0]
types = recv_exact(s, n_types)
if 1 not in types:
    raise SystemExit(f"server does not offer no-auth (types={list(types)})")
s.sendall(bytes([1]))
sec = struct.unpack(">I", recv_exact(s, 4))[0]
if sec != 0:
    raise SystemExit(f"security result {sec}")
s.sendall(bytes([1]))  # shared
width, height = struct.unpack(">HH", recv_exact(s, 4))
recv_exact(s, 16)  # pixel format
name_len = struct.unpack(">I", recv_exact(s, 4))[0]
recv_exact(s, name_len)
print(f"connected {width}x{height} ({mode})", flush=True)

# SetEncodings (Raw 0 + PointerTypeChange 0xFFFFFEFF/-257) makes QEMU
# recalculate `vs->absolute` for this client. Without SetEncodings it treats
# positions as relative deltas; buttons would work, absolute axes would not.
s.sendall(struct.pack(">BBHii", 2, 0, 2, 0, -257))
time.sleep(0.1)


def pointer(x, y, mask=0):
    s.sendall(struct.pack(">BBHH", 5, mask, x, y))
    time.sleep(0.05)


if mode == "moves":
    for x, y in ((200, 150), (600, 300), (900, 500)):
        pointer(x, y)
        time.sleep(0.35)
    print("sent moves (200,150) (600,300) (900,500)", flush=True)
elif mode == "flicker":
    # A moving hand across the screen, no clicks: only the cursor changes.
    for i in range(24):
        x = 120 + (i * 61) % 780
        y = 140 + (i * 43) % 520
        pointer(x, y)
        time.sleep(0.5)
    print("sent 24 flicker moves over ~13 s", flush=True)
elif mode == "click":
    if len(args) != 2:
        raise SystemExit("click needs X and Y")
    x, y = int(args[0]), int(args[1])
    pointer(x, y)
    time.sleep(0.15)
    pointer(x, y, 1)
    time.sleep(0.15)
    pointer(x, y, 0)
    time.sleep(0.3)
    print(f"clicked ({x},{y})", flush=True)
elif mode == "doubleclick":
    if len(args) != 2:
        raise SystemExit("doubleclick needs X and Y")
    x, y = int(args[0]), int(args[1])
    pointer(x, y)
    for _ in range(2):
        pointer(x, y, 1)
        time.sleep(0.04)
        pointer(x, y, 0)
        time.sleep(0.08)
    print(f"double-clicked ({x},{y})", flush=True)
elif mode == "drag":
    if len(args) != 4:
        raise SystemExit("drag needs X1 Y1 X2 Y2")
    x1, y1, x2, y2 = (int(value) for value in args)
    pointer(x1, y1)
    time.sleep(0.1)
    pointer(x1, y1, 1)
    time.sleep(0.1)
    steps = 10
    for index in range(1, steps + 1):
        x = x1 + (x2 - x1) * index // steps
        y = y1 + (y2 - y1) * index // steps
        pointer(x, y, 1)
        time.sleep(0.04)
    time.sleep(0.1)
    pointer(x2, y2, 0)
    time.sleep(0.3)
    print(f"dragged ({x1},{y1}) -> ({x2},{y2})", flush=True)
else:
    raise SystemExit(f"unknown mode {mode!r}")
s.close()
PY
}

# --- window drag + edge resize ---------------------------------------------
# The initial terminal window is maximized. Double-click its title bar to
# restore the exact previous rectangle, then drag it by the title bar and
# resize it from the bottom-right grip. The button press must reach
# `Desktop::pointer_move_to`, which owns the drag/resize gesture state.
ppm_diff() {
  python3 - "$1" "$2" <<'PY'
import pathlib
import sys


def read_ppm(path):
    data = pathlib.Path(path).read_bytes()
    if not data.startswith(b"P6"):
        raise SystemExit("not P6")
    pos = 2
    fields = []
    while len(fields) < 3:
        while data[pos:pos + 1].isspace():
            pos += 1
        if data[pos:pos + 1] == b"#":
            while data[pos:pos + 1] != b"\n":
                pos += 1
            continue
        start = pos
        while not data[pos:pos + 1].isspace():
            pos += 1
        fields.append(int(data[start:pos]))
    pos += 1
    width, height, _ = fields
    return width, height, data[pos:pos + width * height * 3]


wa, ha, a = read_ppm(sys.argv[1])
wb, hb, b = read_ppm(sys.argv[2])
if (wa, ha) != (wb, hb):
    print(0)
    raise SystemExit(0)
different = 0
for i in range(0, len(a), 3):
    if a[i:i + 3] != b[i:i + 3]:
        different += 1
print(different)
PY
}

echo "== window geometry: restore, drag, edge resize =="
if ! rfb_pointer doubleclick 400 10; then
  echo "FAIL: RFB restore double-click failed" >&2
  exit 1
fi
sleep 0.5
shot "$OUT_ABS/screen-restored.ppm" || { echo "FAIL: screendump restored" >&2; exit 1; }

if ! rfb_pointer drag 300 25 460 130; then
  echo "FAIL: RFB title-bar drag failed" >&2
  exit 1
fi
sleep 0.5
shot "$OUT_ABS/screen-after-drag.ppm" || { echo "FAIL: screendump after drag" >&2; exit 1; }
DRAG_DIFF=$(ppm_diff "$OUT_ABS/screen-restored.ppm" "$OUT_ABS/screen-after-drag.ppm")
echo "drag screenshot diff: ${DRAG_DIFF} pixels"
if [ "${DRAG_DIFF:-0}" -lt 500 ]; then
  echo "FAIL: dragging the title bar did not move/repaint the window (${DRAG_DIFF} < 500)" >&2
  exit 1
fi
echo "PASS: title-bar drag moved the window"

if ! rfb_pointer drag 997 717 900 650; then
  echo "FAIL: RFB edge resize failed" >&2
  exit 1
fi
sleep 0.5
shot "$OUT_ABS/screen-after-resize.ppm" || { echo "FAIL: screendump after resize" >&2; exit 1; }
RESIZE_DIFF=$(ppm_diff "$OUT_ABS/screen-after-drag.ppm" "$OUT_ABS/screen-after-resize.ppm")
echo "resize screenshot diff: ${RESIZE_DIFF} pixels"
if [ "${RESIZE_DIFF:-0}" -lt 500 ]; then
  echo "FAIL: edge resize did not change the window (${RESIZE_DIFF} < 500)" >&2
  exit 1
fi
echo "PASS: bottom-right edge resize changed the window"
if command -v convert >/dev/null 2>&1; then
  convert "$OUT_ABS/screen-after-resize.ppm" "$OUT_ABS/screen-after-resize.png" 2>/dev/null || true
  convert "$OUT_ABS/screen-after-resize.ppm" build/window-resize-live.png 2>/dev/null || true
fi

echo "capturing the idle screenshot ..."
shot "$OUT_ABS/screen-before.ppm" || { echo "FAIL: screendump before input" >&2; exit 1; }
echo "idle baseline: $(last_stat)"

echo "sending three pointer moves over VNC (RFB port ${VNC_PORT}) ..."
if ! rfb_pointer moves; then
  echo "FAIL: RFB pointer injection failed" >&2
  exit 1
fi
sleep 1.0
echo "capturing the screenshot after the moves ..."
shot "$OUT_ABS/screen-after-move.ppm" || { echo "FAIL: screendump after moves" >&2; exit 1; }

# From here on: pure pointer motion (no clicks) until the launcher phase. The
# stats line(s) printed in this window are the flicker metric.
STATS_BASE="$(stats_count)"
echo "flicker phase: continuous pointer motion for ~13 s (stats baseline ${STATS_BASE}) ..."
if ! rfb_pointer flicker; then
  echo "FAIL: RFB flicker injection failed" >&2
  exit 1
fi
sleep 0.5
STATS_AFTER_FLICKER="$(stats_count)"
shot "$OUT_ABS/screen-after-flicker.ppm" || { echo "FAIL: screendump after flicker" >&2; exit 1; }

# --- start menu clicks -------------------------------------------------------
click_launcher() {
  local row="$1"; local label="$2"; local pattern="$3"
  local y=$((MENU_TOP + 6 + 26 + row * 24 + 12))
  echo "clicking the rkos logo and start menu row ${row} (${label}) at (${MENU_X},${y}) ..."
  if ! rfb_pointer click "$START_X" "$START_Y"; then
    echo "FAIL: RFB click on the rkos logo failed" >&2
    exit 1
  fi
  sleep 0.25
  if ! rfb_pointer click "$MENU_X" "$y"; then
    echo "FAIL: RFB click on the menu entry ${label} failed" >&2
    exit 1
  fi
  if ! wait_for_ere "$pattern" 150; then
    echo "FAIL: start menu entry ${label} did not open a window" >&2
    tr -d '\r' < "$SERIAL" | tail -30 >&2 || true
    exit 1
  fi
  echo "PASS: start menu entry ${label} opened a window"
}

click_launcher 0 "Terminal" \
  "Terminal geoeffnet \\(Launcher\\)|terminal\\.elf als Fenster geoeffnet"
click_launcher 1 "Sysinfo" \
  "Sysinfo geoeffnet \\(Launcher\\)|app: sysinfo\\.elf geladen"
click_launcher 2 "Dateien" \
  "Files geoeffnet \\(Launcher\\)|app: files\\.elf geladen"
click_launcher 3 "GameBoy" \
  "GameBoy-App geoeffnet|gb\\.elf geladen|keine ROM unter /roms"

# Show the open start menu in a live screenshot, then dismiss it with a click
# on the desktop (the menu must not leak into the typing phase).
echo "opening the start menu for a screenshot ..."
if ! rfb_pointer click "$START_X" "$START_Y"; then
  echo "FAIL: RFB click on the rkos logo failed" >&2
  exit 1
fi
sleep 0.4
shot "$OUT_ABS/screen-startmenu.ppm" || { echo "FAIL: screendump of the start menu" >&2; exit 1; }
if ! rfb_pointer click 500 400; then
  echo "FAIL: RFB dismiss click failed" >&2
  exit 1
fi
sleep 0.2

# Give the window opens one full stats interval to show up in `present_kb`.
for _ in $(seq 1 40); do
  if [ "$(stats_count)" -gt "$STATS_AFTER_FLICKER" ]; then
    break
  fi
  sleep 0.3
done
STATS_AFTER_LAUNCH="$(stats_count)"
sleep 0.5
echo "capturing the screenshot after opening the launcher windows ..."
shot "$OUT_ABS/screen-after-launchers.ppm" || { echo "FAIL: screendump after launchers" >&2; exit 1; }

# The keyboard must still work while the tablet owns the second ring: type a
# word over VNC and check the keyboard driver's debug line.
echo "typing 'version' over VNC (keyboard/mouse coexistence) ..."
if ! python3 scripts/vnc-type.py "$VNC_PORT" "version" >/dev/null; then
  echo "FAIL: VNC typing failed" >&2
  exit 1
fi
sleep 0.6

# --- serial assertions -------------------------------------------------------
FAIL=0
check_log() {
  local pattern="$1"
  local label="$2"
  if grep -aqF -- "$pattern" "$SERIAL"; then
    echo "PASS: $label"
  else
    echo "FAIL: $label (missing '$pattern' in the serial log)" >&2
    FAIL=1
  fi
}
check_log "virtio: mouse name \"QEMU Virtio Tablet\"" "tablet selected by name"
check_log "desktop: virtio-tablet ready" "desktop integrated the tablet"
check_log "desktop: virtio-keyboard ready" "keyboard still initialized (second ring)"
check_log "de: compositor 1024x768" "DE compositor active"
check_log "input: mouse move" "absolute motion reached the driver"
check_log "input: mouse button left pressed" "left press reached the driver"
check_log "input: mouse button left released" "left release reached the driver"
check_log "input: kbd" "keyboard still delivers keys while the tablet is active"

if grep -aqF -- "virtio: no free ring memory" "$SERIAL"; then
  echo "FAIL: the second virtio transport could not claim a ring" >&2
  FAIL=1
fi

# --- screenshot conversion + diff + flicker metric (stdlib only) -------------
python3 - "$OUT_ABS/screen-before.ppm" "$OUT_ABS/screen-after-move.ppm" \
  "$OUT_ABS/screen-after-launchers.ppm" "$OUT_ABS/screen-before.png" \
  "$OUT_ABS/screen-after-move.png" "$OUT_ABS/screen-after-launchers.png" \
  "$SERIAL" "$STATS_BASE" "$STATS_AFTER_FLICKER" "$STATS_AFTER_LAUNCH" \
  "$FULL_FRAME_KB" <<'PY'
import pathlib
import os
import re
import struct
import sys
import zlib

before_ppm, move_ppm, launch_ppm = sys.argv[1:4]
before_png, move_png, launch_png = sys.argv[4:7]
serial_path = sys.argv[7]
stats_base = int(sys.argv[8])
stats_after_flicker = int(sys.argv[9])
stats_after_launch = int(sys.argv[10])
full_frame_kb = int(sys.argv[11])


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


def diff_pixels(rows_a, rows_b):
    different = 0
    for row_a, row_b in zip(rows_a, rows_b):
        for i in range(0, len(row_a), 3):
            if row_a[i:i + 3] != row_b[i:i + 3]:
                different += 1
    return different


wb, hb, rows_before = read_ppm(before_ppm)
wm, hm, rows_move = read_ppm(move_ppm)
wl, hl, rows_launch = read_ppm(launch_ppm)
if (wb, hb) != (wm, hm) or (wb, hb) != (wl, hl):
    print(f"FAIL: screenshot sizes differ ({wb}x{hb}, {wm}x{hm}, {wl}x{hl})")
    sys.exit(1)
write_png(before_png, wb, hb, rows_before)
write_png(move_png, wm, hm, rows_move)
write_png(launch_png, wl, hl, rows_launch)

move_diff = diff_pixels(rows_before, rows_move)
launch_diff = diff_pixels(rows_before, rows_launch)
print(f"screen {wb}x{hb}, {wb * hb} pixels")
print(f"diff before -> after-move      : {move_diff} pixels")
print(f"diff before -> after-launchers : {launch_diff} pixels")

# The cursor must follow the last RFB position (900,500 -> hotspot ~899,499):
# count near-white pixels in a small box around the target. The client area
# there is the dark terminal background, so a drawn arrow stands out.
target_x, target_y = 900, 500
radius = 24
cursor_px = 0
for y in range(max(0, target_y - radius), min(hb, target_y + radius)):
    row = rows_move[y]
    for x in range(max(0, target_x - radius), min(wb, target_x + radius)):
        i = x * 3
        if row[i] >= 240 and row[i + 1] >= 240 and row[i + 2] >= 240:
            cursor_px += 1
print(f"cursor pixels near (900,500): {cursor_px}")

ok = True
# --- flicker metric: parse the kernel's 5 s statistics lines ----------------
serial = pathlib.Path(serial_path).read_bytes().replace(b"\r", b"").replace(b"\0", b"")
stats = []
for match in re.finditer(rb"desktop: fps=(\d+) present_kb=(\d+)", serial):
    stats.append((int(match.group(1)), int(match.group(2))))

mouse_stats = stats[stats_base:stats_after_flicker]
window_stats = stats[stats_after_flicker:stats_after_launch]
print(f"stats lines: {len(stats)} (base={stats_base}, after_flicker={stats_after_flicker}, after_launch={stats_after_launch})")
if stats:
    fps, kb = stats[0]
    print(f"idle baseline        : fps={fps} present_kb={kb}")
for index, (fps, kb) in enumerate(mouse_stats):
    print(f"mouse move window {index}: fps={fps} present_kb={kb}")
for index, (fps, kb) in enumerate(window_stats):
    print(f"window open window {index}: fps={fps} present_kb={kb}")

ok = True
if not mouse_stats:
    print("FAIL: no stats line during the pure mouse-motion phase", file=sys.stderr)
    ok = False
else:
    mouse_max = max(kb for _, kb in mouse_stats)
    mouse_fps = max(fps for fps, _ in mouse_stats)
    print(
        f"mouse-only present_kb: max={mouse_max} KiB (full frame {full_frame_kb} KiB; "
        "0 KiB = integer-rounded, i.e. < 1 KiB per present)"
    )
    if mouse_max >= full_frame_kb // 4:
        print(
            f"FAIL: a pure mouse frame copied {mouse_max} KiB (>= {full_frame_kb // 4} KiB)",
            file=sys.stderr,
        )
        ok = False
    if mouse_fps < 2:
        print(
            f"FAIL: mouse phase only reached fps={mouse_fps} (motion not presented?)",
            file=sys.stderr,
        )
        ok = False
if not window_stats:
    print("FAIL: no stats line after opening the launcher windows", file=sys.stderr)
    ok = False
else:
    window_max = max(kb for _, kb in window_stats)
    print(f"window-open present_kb: max={window_max} KiB (full frame {full_frame_kb} KiB)")
    # Opening maximized windows changes mostly title bars/text over the same
    # dark background, so row-diffing keeps even that present far below a full
    # frame. It must still be larger than a pure cursor frame.
    if window_max >= full_frame_kb:
        print(
            f"FAIL: window open copied a full frame ({window_max} KiB >= {full_frame_kb} KiB)",
            file=sys.stderr,
        )
        ok = False
    if mouse_stats and window_max <= max(kb for _, kb in mouse_stats):
        print("FAIL: window present was not larger than a mouse present", file=sys.stderr)
        ok = False

if move_diff < 50:
    print(
        f"FAIL: moving the pointer did not change the screen ({move_diff} < 50 pixels)",
        file=sys.stderr,
    )
    ok = False
elif cursor_px < 20:
    print(
        f"FAIL: no cursor drawn near the last RFB position ({cursor_px} < 20 pixels)",
        file=sys.stderr,
    )
    ok = False
else:
    print("PASS: the pointer move changed the framebuffer and the cursor followed")
if launch_diff < 5000:
    print(
        f"FAIL: launcher windows did not change the screen ({launch_diff} < 5000 pixels)",
        file=sys.stderr,
    )
    ok = False
else:
    print("PASS: the launcher windows changed the framebuffer")
sys.exit(0 if ok else 1)
PY
if [ $? -ne 0 ]; then
  FAIL=1
fi

# --- report ------------------------------------------------------------------
echo "--- serial log (mouse, compositor, launcher lines) ---"
tr -d '\r\000' < "$SERIAL" | grep -aE "virtio: mouse|desktop: (virtio-|compositor|fps=|.*Launcher)|input: (mouse|kbd)|app: (terminal|sysinfo|files)" | tail -35 || true
echo "--- artifacts ---"
ls -l "$OUT_ABS"/screen-* 2>/dev/null || true

if [ "$FAIL" -ne 0 ]; then
  echo "FAIL: mouse/compositor test failed" >&2
  echo "serial log: $SERIAL" >&2
  exit 1
fi
echo "PASS: virtio-tablet + compositor test"
echo "artifacts: $OUT_ABS/screen-before.png, screen-after-move.png, screen-after-launchers.png, screen-startmenu.ppm"
