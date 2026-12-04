#!/usr/bin/env bash
# End-to-end flicker/dirty-rect test for the rkos desktop compositor.
#
# Boots the desktop kernel with QEMU `ramfb`, `virtio-keyboard-device` and
# `virtio-tablet-device`, moves the pointer 20 times through the VNC/RFB
# server, takes HMP screendumps and verifies:
#
#   1. the DE reports its lazy compositor
#      (`de: compositor 1024x768, backbuffer 3 MiB`) and the first full frame
#      (`de: first frame (full) presented`),
#   2. the steady-state `desktop: fps=X present_kb=Y` lines exist and
#      `present_kb` stays in the 1-8 KiB range (hard limit 16 KiB) instead of
#      a full 3072 KiB frame,
#   3. per-step screenshots: no step diff exceeds 1 % of the screen and the
#      maximum diff is below 0.1 % - the row-diff only touches cursor rows,
#   4. the final screenshot is correct: the drawn cursor sits at the last
#      injected point, the focused window frame/title bar and the taskbar are
#      visible,
#   5. the before/after screenshots differ only in a small area (cursor +
#      clock), not across the whole screen.
#
# usage: scripts/flicker-test.sh [--timeout SEC] [--kernel ELF] [--out DIR]
#                                [--no-build]
#
# Artifacts (under build/flickertest/ by default):
#   serial.log, qemu.log, screen-before.ppm/png, screen-after.ppm/png
#
# VNC display :11 (RFB 5911, websocket 5711) and a private monitor socket, so
# the live dashboard on 5901/5701 is untouched.
#
# Run this as a managed background job: a cold QEMU boot takes ~60-100 s
# without KVM. The script is deliberately bounded by --timeout (default 200 s).
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

KERNEL=""
OUT="build/flickertest"
TIMEOUT=200
DO_BUILD=1
VNC_DISPLAY=11
VNC_PORT=5911
WS_PORT=5711

while [ $# -gt 0 ]; do
  case "$1" in
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --kernel) KERNEL="$2"; DO_BUILD=0; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --no-build) DO_BUILD=0; shift ;;
    -h|--help)
      sed -n '2,40p' "$0" | sed 's/^# \{0,1\}//'
      exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

mkdir -p "$OUT" build
OUT_ABS="$(cd "$OUT" && pwd)"
SERIAL="$OUT_ABS/serial.log"
MON="$(pwd)/build/flicker-mon.sock"
QLOG="$OUT_ABS/qemu.log"
BEFORE_PPM="$OUT_ABS/screen-before.ppm"
AFTER_PPM="$OUT_ABS/screen-after.ppm"
BEFORE_PNG="$OUT_ABS/screen-before.png"
AFTER_PNG="$OUT_ABS/screen-after.png"
STEP_DIR="$OUT_ABS/steps"

if [ "$DO_BUILD" -eq 1 ]; then
  echo "building desktop kernel (compositor) ..."
  if ! (cd crates/kernel/kernel-boot && cargo build --release); then
    echo "FAIL: kernel build failed" >&2
    exit 1
  fi
  KERNEL="crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel"
fi
if [ -z "$KERNEL" ]; then
  KERNEL="crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel"
fi
if [ ! -f "$KERNEL" ]; then
  echo "FAIL: kernel ELF missing: $KERNEL" >&2
  exit 1
fi

# The VNC/websocket ports must be free; fail early instead of confusing QEMU.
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
PY
then
  echo "FAIL: VNC/WebSocket test ports are busy (is another test running?)" >&2
  exit 1
fi

rm -f "$SERIAL" "$QLOG" "$MON" "$BEFORE_PPM" "$AFTER_PPM" \
      "$BEFORE_PNG" "$AFTER_PNG"
rm -rf "$STEP_DIR"
mkdir -p "$STEP_DIR"

echo "booting $KERNEL (ramfb + virtio-tablet, display :${VNC_DISPLAY}) ..."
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

DEADLINE=$((SECONDS + TIMEOUT))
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

# Wait for the boot banner first, then for the compositor/desktop lines. The
# timeout argument is in 0.2 s ticks so it follows the remaining script budget.
wait_until() {
  local pattern="$1"
  while [ "$SECONDS" -lt "$DEADLINE" ]; do
    if grep -aqF -- "$pattern" "$SERIAL" 2>/dev/null; then
      return 0
    fi
    if ! kill -0 "$QPID" 2>/dev/null; then
      return 1
    fi
    sleep 0.2
  done
  return 1
}

if ! wait_until "rkos kernel: boot OK"; then
  echo "FAIL: kernel boot banner missing within ${TIMEOUT}s" >&2
  tail -20 "$QLOG" >&2 || true
  tr -d '\r' < "$SERIAL" | tail -30 >&2 || true
  exit 1
fi
if ! wait_until "de: first frame (full) presented"; then
  echo "FAIL: DE never presented its first full frame (compositor/direct?)" >&2
  tr -d '\r' < "$SERIAL" | tail -40 >&2 || true
  exit 1
fi
if ! wait_until "desktop: virtio-tablet ready"; then
  echo "FAIL: desktop did not report the virtio-tablet" >&2
  tr -d '\r' < "$SERIAL" | tail -40 >&2 || true
  exit 1
fi
if ! wait_until "desktop: terminal window open"; then
  echo "FAIL: desktop window did not open" >&2
  tr -d '\r' < "$SERIAL" | tail -40 >&2 || true
  exit 1
fi

# The first 5 s statistics window contains the one-off full-frame sync. Wait
# for it and use it as the baseline, so the flicker target applies to
# steady-state pointer presents (same idea as scripts/qemu-mouse-test.sh).
echo "waiting for the startup statistics line (baseline) ..."
if ! wait_until "desktop: fps="; then
  echo "FAIL: no 'desktop: fps=' statistics line appeared" >&2
  tr -d '\r' < "$SERIAL" | tail -40 >&2 || true
  exit 1
fi
STATS_BASE=$(grep -ac "desktop: fps=" "$SERIAL" 2>/dev/null || true)
STATS_BASE=${STATS_BASE:-0}

# --- screendump helper (same as scripts/qemu-mouse-test.sh) ------------------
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

# Let the first paced frames reach the surface before the baseline shot.
sleep 1.0
echo "capturing the baseline screenshot ..."
shot "$BEFORE_PPM" || { echo "FAIL: screendump before movement" >&2; exit 1; }

# --- 20 absolute pointer moves over RFB --------------------------------------
# A zig-zag across the desktop, ending at (700, 300). The 0.4 s spacing
# spreads the moves across several 5 s statistics windows instead of one
# burst, so the `fps=`/`present_kb=` lines really describe pointer traffic.
POSITIONS=(
  "150 150" "220 180" "290 210" "360 240" "430 270"
  "500 300" "570 330" "640 360" "710 390" "780 420"
  "780 360" "710 330" "640 300" "570 270" "500 240"
  "430 210" "360 180" "290 150" "500 300" "700 300"
)
echo "moving the pointer 20x over VNC (RFB port ${VNC_PORT}) ..."
STEP_INDEX=0
for position in "${POSITIONS[@]}"; do
  # shellcheck disable=SC2086
  set -- $position
  if ! python3 scripts/vnc-mouse.py "$VNC_PORT" "$1" "$2" 0 >/dev/null; then
    echo "FAIL: RFB pointer injection failed at ($1, $2)" >&2
    exit 1
  fi
  sleep 0.4
  STEP_INDEX=$((STEP_INDEX + 1))
  STEP_PPM=$(printf '%s/step-%02d.ppm' "$STEP_DIR" "$STEP_INDEX")
  shot "$STEP_PPM" || {
    echo "FAIL: screendump after pointer move $STEP_INDEX" >&2
    exit 1
  }
done
sleep 1.5

echo "capturing the screenshot after the moves ..."
shot "$AFTER_PPM" || { echo "FAIL: screendump after movement" >&2; exit 1; }

# Wait until at least two more fps lines were logged after the movement
# started, so the statistics definitely cover the pointer traffic.
WAIT_STATS=$((SECONDS + 20))
while [ "$SECONDS" -lt "$WAIT_STATS" ]; do
  NOW=$(grep -ac "desktop: fps=" "$SERIAL" 2>/dev/null || true)
  NOW=${NOW:-0}
  if [ "$NOW" -ge $((STATS_BASE + 2)) ]; then
    break
  fi
  sleep 0.5
done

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
check_log "de: compositor 1024x768, backbuffer 3 MiB" \
  "DE compositor + 3 MiB backbuffer announced"
check_log "de: first frame (full) presented" "first frame full sync"
check_log "desktop: virtio-tablet ready" "tablet integrated"
if grep -aqE "PANIC|panicked at|kernel panic" "$SERIAL"; then
  echo "FAIL: kernel panic in the serial log" >&2
  FAIL=1
else
  echo "PASS: no kernel panic"
fi

# --- screenshot + statistics validation (python3 stdlib only) ----------------
# shellcheck disable=SC2206
STEP_PPMS=("$STEP_DIR"/step-*.ppm)
python3 - "$SERIAL" "$BEFORE_PPM" "$AFTER_PPM" "$BEFORE_PNG" "$AFTER_PNG" \
  "$STATS_BASE" "${STEP_PPMS[@]}" <<'PY'
import pathlib
import re
import struct
import sys
import zlib

serial_path, before_ppm, after_ppm, before_png, after_png = sys.argv[1:6]
stats_base = int(sys.argv[6])
step_ppms = sys.argv[7:]
log = pathlib.Path(serial_path).read_bytes().replace(b"\x00", b"").decode(
    "latin-1", "replace"
)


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
        raw.append(0)
        raw.extend(row)
    png = (
        b"\x89PNG\r\n\x1a\n"
        + png_chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
        + png_chunk(b"IDAT", zlib.compress(bytes(raw), 6))
        + png_chunk(b"IEND", b"")
    )
    pathlib.Path(path).write_bytes(png)


def pixel(rows, x, y):
    off = x * 3
    return tuple(rows[y][off:off + 3])


def count_color(rows, rgb, y0=0, y1=None):
    total = 0
    needle = bytes(rgb)
    for row in rows[y0:y1]:
        for i in range(0, len(row), 3):
            if row[i:i + 3] == needle:
                total += 1
    return total


def diff_pixels(rows_a, rows_b):
    different = 0
    for row_a, row_b in zip(rows_a, rows_b):
        for i in range(0, len(row_a), 3):
            if row_a[i:i + 3] != row_b[i:i + 3]:
                different += 1
    return different


fail = False

# --- 1. fps / present_kb statistics -----------------------------------------
stats = [(int(f), int(k)) for f, k in re.findall(
    r"desktop: fps=(\d+) present_kb=(\d+)", log
)]
print(f"statistics lines: {stats} (startup baseline index {stats_base})")
measured_stats = stats[stats_base:]
if not measured_stats:
    print(f"FAIL: no 'desktop: fps=' line after the startup baseline")
    fail = True
else:
    max_kb = max(k for _, k in measured_stats)
    sum_kb = sum(k for _, k in measured_stats)
    max_fps = max(f for f, _ in measured_stats)
    print(f"fps max={max_fps}, present_kb max={max_kb} KiB, sum={sum_kb} KiB")
    # Target from the compositor spec: 1-8 KiB per pointer present, 16 KiB
    # hard limit; a full 1024x768 frame would be 3072 KiB.
    if max_kb >= 16:
        print(f"FAIL: present_kb={max_kb} exceeds the 16 KiB limit")
        fail = True
    elif max_kb == 0:
        print("PASS: present_kb=0 (< 1 KiB per present, integer-rounded)")
    elif max_kb > 8:
        print(f"WARN: present_kb={max_kb} is above the 1-8 KiB target range")
    else:
        print(f"PASS: present_kb={max_kb} is in the 1-8 KiB target range")
    # Extra guard against a full-frame stream: 50 % of 60 full frames.
    if sum_kb >= (60 * 3072) // 2:
        print(f"FAIL: sum present_kb={sum_kb} exceeds 50 % of 60 full frames")
        fail = True
    else:
        print(f"PASS: sum present_kb={sum_kb} far below 60 full frames")
    if max_fps == 0:
        print("FAIL: no frames were presented while the pointer moved")
        fail = True

# --- 2. screenshots ----------------------------------------------------------
wb, hb, rows_before = read_ppm(before_ppm)
wa, ha, rows_after = read_ppm(after_ppm)
if (wb, hb) != (wa, ha):
    print(f"FAIL: screenshot sizes differ ({wb}x{hb} vs {wa}x{ha})")
    sys.exit(1)
if (wb, hb) != (1024, 768):
    print(f"FAIL: unexpected screen size {wb}x{hb} (expected 1024x768)")
    fail = True
write_png(before_png, wb, hb, rows_before)
write_png(after_png, wa, ha, rows_after)

# Final pointer position is (700, 300); the DE arrow's hotspot is top-left.
# Row 0/col 0 is the black outline, row 2/col 1 is the white body.
cursor_black = pixel(rows_after, 700, 300) == (0, 0, 0)
cursor_white = pixel(rows_after, 701, 302) == (255, 255, 255)
cursor_outline = pixel(rows_after, 702, 302) == (0, 0, 0)
if not (cursor_black and cursor_white and cursor_outline):
    print(
        "FAIL: cursor not visible at the last injected point (700,300): "
        f"outline={pixel(rows_after, 700, 300)}, "
        f"body={pixel(rows_after, 701, 302)}, "
        f"right={pixel(rows_after, 702, 302)}"
    )
    fail = True
else:
    print("PASS: cursor drawn at the last injected point (700,300)")

# Default theme is Orchis Dark (`rkos-theme`): indigo accent, soft surfaces.
accent = (0x7C, 0x6C, 0xF5)
titlebar = (0x2A, 0x2B, 0x31)
taskbar = (0x1C, 0x1D, 0x21)
accent_count = count_color(rows_after, accent)
title_count = count_color(rows_after, titlebar)
taskbar_count = count_color(rows_after, taskbar, hb - 30, hb)
print(
    f"desktop colours: accent={accent_count}, "
    f"titlebar_focused={title_count}, taskbar={taskbar_count}"
)
if accent_count < 100:
    print("FAIL: focused window accent frame not visible")
    fail = True
elif title_count < 1000:
    print("FAIL: focused title bar not visible (window missing?)")
    fail = True
elif taskbar_count < 1000:
    print("FAIL: taskbar not visible")
    fail = True
else:
    print("PASS: focused window frame, title bar and taskbar are visible")

seen = set()
for y in range(0, hb, 3):
    row = rows_after[y]
    for x in range(0, wb, 7):
        off = x * 3
        seen.add(row[off:off + 3])
print(f"distinct sampled colours: {len(seen)}")
if len(seen) < 20:
    print(f"FAIL: screen looks blank ({len(seen)} colours)")
    fail = True

# --- 4. per-step frame diffs ------------------------------------------------
# Every captured step is compared to the previous one: with a working row-diff
# only the old/new cursor rows (plus a clock digit) may change. A full-frame
# presentation would show up as a diff close to `total`.
step_rows = []
for path in step_ppms:
    w, h, rows = read_ppm(path)
    if (w, h) != (wb, hb):
        print(f"FAIL: step screenshot {path} has size {w}x{h}")
        fail = True
        continue
    step_rows.append((path, rows))
    write_png(str(pathlib.Path(path).with_suffix(".png")), w, h, rows)

total = wb * hb
limit_1pct = total // 100
limit_01pct = total // 1000
if len(step_rows) != 20:
    print(f"FAIL: expected 20 per-step screenshots, got {len(step_rows)}")
    fail = True

prev_rows = rows_before
step_diffs = []
for path, rows in step_rows:
    step_diffs.append((diff_pixels(prev_rows, rows), pathlib.Path(path).name))
    prev_rows = rows
step_diffs.append((diff_pixels(prev_rows, rows_after), "after"))
worst = max(step_diffs, key=lambda item: item[0])
print(
    "step diffs (pixels): "
    + ", ".join(f"{name}={count}" for count, name in step_diffs)
)
above_1pct = [item for item in step_diffs if item[0] > limit_1pct]
if above_1pct:
    print(f"FAIL: {len(above_1pct)} frames above 1 % ({limit_1pct} px): {above_1pct[:5]}")
    fail = True
else:
    print(f"PASS: 0 frames above 1 % of the screen (limit {limit_1pct} px)")
if worst[0] >= limit_01pct:
    print(
        f"FAIL: max frame diff {worst[0]} px ({worst[1]}) "
        f">= 0.1 % of the screen ({limit_01pct} px)"
    )
    fail = True
else:
    print(
        f"PASS: max frame diff {worst[0]} px ({worst[1]}) "
        f"< 0.1 % of the screen ({limit_01pct} px)"
    )

# The whole run (first vs last screenshot) must stay localised as well.
move_diff = diff_pixels(rows_before, rows_after)
print(f"diff before -> after: {move_diff} of {total} pixels")
if move_diff < 50:
    print(f"FAIL: pointer movement did not change the screen ({move_diff} pixels)")
    fail = True
elif move_diff >= limit_01pct:
    print(
        f"FAIL: before/after diff {move_diff} px >= 0.1 % of the screen "
        f"({limit_01pct} px)"
    )
    fail = True
else:
    print(f"PASS: before/after diff {move_diff} px < 0.1 % of the screen")

if fail:
    sys.exit(1)
print("PASS: flicker/dirty-rect validation")
PY
if [ $? -ne 0 ]; then
  FAIL=1
fi

# --- report ------------------------------------------------------------------
echo "--- serial log (desktop) ---"
tr -d '\r\000' < "$SERIAL" | grep -aE "desktop: compositor|desktop: fps=|desktop: virtio-|PANIC|panic" | tail -30 || true
echo "--- artifacts ---"
ls -l "$BEFORE_PNG" "$AFTER_PNG" 2>/dev/null || true
echo "step screenshots: $(ls "$STEP_DIR"/step-*.png 2>/dev/null | wc -l) PNGs in $STEP_DIR"

if [ "$FAIL" -ne 0 ]; then
  echo "FAIL: flicker test failed" >&2
  echo "serial log: $SERIAL" >&2
  exit 1
fi
# The per-step PPMs are only needed for the diff; keep the PNGs as artifacts.
rm -f "$STEP_DIR"/*.ppm
echo "PASS: flicker/dirty-rect test"
echo "artifacts: $BEFORE_PNG, $AFTER_PNG, $STEP_DIR/step-*.png"
