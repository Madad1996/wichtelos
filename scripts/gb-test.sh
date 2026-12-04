#!/usr/bin/env bash
# End-to-end test: Game Boy app from the initramfs.
#
# Boots the DE, clicks launcher 4 ("GameBoy"), verifies:
#   1. `/bin/gb.elf` is loaded and `/roms/tobu.gb` is handed over via ABI v2
#      (`gb: ROM ... an App uebergeben`, `gb: ROM geladen`),
#   2. the 160x144 frame is visible (3x scaled) in the window and has >1 colour,
#   3. two screenshots taken ~0.6 s apart differ (animation runs),
#   4. the kernel reports >= 20 fps after the animation tick was enabled.
#
# usage: scripts/gb-test.sh [--timeout SEC] [--out DIR] [--esp IMG] [--no-build]
#
# Artifacts: build/gb-test/serial.log, qemu.log, screen-gb1.png, screen-gb2.png.
# The VNC server uses a free port in 5960..5980, separate from the dashboard.
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

TIMEOUT=240
OUT=build/gb-test
ESP=build/esp-gb-test.img
DO_BUILD=1
USE_F6=0
# Pick a free VNC port (a stale QEMU from an interrupted run must not block).
VNC_PORT=$((5960 + RANDOM % 20))
while ss -ltn 2>/dev/null | grep -q ":${VNC_PORT} "; do
  VNC_PORT=$((VNC_PORT + 1))
done
VNC_DISPLAY=$((VNC_PORT - 5900))
while [ $# -gt 0 ]; do
  case "$1" in
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --esp) ESP="$2"; DO_BUILD=0; shift 2 ;;
    --no-build) DO_BUILD=0; shift ;;
    --f6) USE_F6=1; shift ;;
    -h|--help) sed -n '2,22p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

OUT_ABS="$(pwd)/$OUT"
SERIAL="$OUT/serial.log"
QEMU_LOG="$OUT/qemu.log"
MON="$OUT_ABS/monitor.sock"
mkdir -p "$OUT"
rm -f "$SERIAL" "$QEMU_LOG" "$MON" "$OUT"/*.ppm "$OUT"/*.png
cp tools/firmware/AAVMF_VARS.fd "$OUT/vars.fd"

EFI=crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi
KERNEL=crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel

if [ "$DO_BUILD" = 1 ]; then
  echo "== building kernel =="
  (cd crates/kernel/kernel-boot && cargo build --release) || { echo "FAIL: kernel build" >&2; exit 1; }
  echo "== building bootloader =="
  (cd crates/bootloader && cargo build --release) || { echo "FAIL: bootloader build" >&2; exit 1; }
  echo "== building apps =="
  scripts/build-apps.sh || { echo "FAIL: app build" >&2; exit 1; }
  scripts/build-esp.sh "$EFI" "$ESP" 64 "$KERNEL" || exit 1
fi

rm -f "$MON"
tools/qemu -M virt -cpu cortex-a57 -smp 2 -m "${RKOS_RAM:-4096}" \
  -display "vnc=127.0.0.1:${VNC_DISPLAY}" \
  -monitor "unix:${MON},server,nowait" \
  -serial "file:${SERIAL}" \
  -device ramfb \
  -device virtio-keyboard-device \
  -device virtio-tablet-device \
  -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
  -drive if=pflash,format=raw,unit=1,file="$OUT/vars.fd" \
  -drive format=raw,file="$ESP",if=none,id=esp,readonly=on \
  -device virtio-blk-device,drive=esp \
  > "$QEMU_LOG" 2>&1 &
QPID=$!
DEADLINE=$((SECONDS + TIMEOUT))

cleanup() {
  # Ask QEMU to exit cleanly through the monitor, then force-kill leftovers.
  if [ -S "$MON" ]; then
    python3 - "$MON" <<'PY' 2>/dev/null || true
import socket, sys
try:
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(1)
    s.connect(sys.argv[1])
    s.sendall(b"quit\n")
    s.close()
except OSError:
    pass
PY
  fi
  kill "$QPID" 2>/dev/null
  ps -o pid= --ppid "$QPID" 2>/dev/null | xargs -r kill 2>/dev/null
  wait "$QPID" 2>/dev/null
}
trap cleanup EXIT

wait_for() {
  local pattern="$1"
  local limit="${2:-150}"
  local start=$SECONDS
  while [ $((SECONDS - start)) -lt "$limit" ]; do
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

shot() {
  local path="$1"
  python3 - "$MON" "$path" <<'PY'
import socket, sys, time
sock, path = sys.argv[1], sys.argv[2]
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(3.0)
s.connect(sock)
time.sleep(0.2)
s.sendall(f"screendump {path}\n".encode())
time.sleep(0.8)
try:
    s.settimeout(0.3)
    s.recv(4096)
except OSError:
    pass
s.close()
PY
  [ -s "$path" ] || { echo "FAIL: screendump $path missing" >&2; return 1; }
  convert "$path" "${path%.ppm}.png" 2>/dev/null || cp "$path" "${path%.ppm}.png"
}

click() {
  local x="$1" y="$2"
  python3 scripts/vnc-mouse.py "$VNC_PORT" "$x" "$y" 1 "$x" "$y" 0 >/dev/null
}

press_f6() {
  python3 - "$VNC_PORT" <<'PY'
import socket, struct, sys, time

def recv_exact(s, n):
    buf = b""
    while len(buf) < n:
        chunk = s.recv(n - len(buf))
        if not chunk:
            raise SystemExit("connection closed")
        buf += chunk
    return buf

port = int(sys.argv[1])
s = socket.create_connection(("127.0.0.1", port), timeout=5)
s.settimeout(5)
if not recv_exact(s, 12).startswith(b"RFB "):
    raise SystemExit("not RFB")
s.sendall(b"RFB 003.008\n")
n = recv_exact(s, 1)[0]
types = recv_exact(s, n)
if 1 not in types:
    raise SystemExit("no no-auth")
s.sendall(bytes([1]))
if struct.unpack(">I", recv_exact(s, 4))[0] != 0:
    raise SystemExit("security failure")
s.sendall(bytes([1]))
recv_exact(s, 4 + 16)
name_len = struct.unpack(">I", recv_exact(s, 4))[0]
recv_exact(s, name_len)
# X11 keysym F6 = 0xFFC3, then release.
for down in (1, 0):
    s.sendall(struct.pack(">BBHI", 4, down, 0, 0xFFC3))
    time.sleep(0.05)
time.sleep(0.2)
s.close()
PY
}

# PPM checks: non-black and distinct colours in the game region, frame diff.
check_frames() {
  python3 - "$OUT_ABS/screen-gb1.ppm" "$OUT_ABS/screen-gb2.ppm" <<'PY'
import sys
from collections import Counter

def read_ppm(path):
    data = open(path, 'rb').read()
    if not data.startswith(b'P6'):
        raise SystemExit(f'{path}: not a P6 PPM')
    idx = 2
    fields = []
    while len(fields) < 3:
        while data[idx:idx+1].isspace():
            idx += 1
        start = idx
        while not data[idx:idx+1].isspace():
            idx += 1
        fields.append(int(data[start:idx]))
    idx += 1
    w, h, _ = fields
    px = data[idx:idx+w*h*3]
    return w, h, px

w, h, a = read_ppm(sys.argv[1])
_, _, b = read_ppm(sys.argv[2])
x0, x1 = 200, min(820, w)
y0, y1 = 40, min(540, h)
colors = Counter()
lit = 0
diff = 0
for y in range(y0, y1, 2):
    for x in range(x0, x1, 2):
        i = (y*w + x) * 3
        pa = a[i:i+3]
        pb = b[i:i+3]
        if pa != b'\x00\x00\x00':
            lit += 1
        colors[pa] += 1
        if pa != pb:
            diff += 1
print(f'game-region lit={lit} colors={len(colors)} diff={diff}')
if lit < 5000:
    raise SystemExit('FAIL: Game Boy frame area is (almost) black')
if len(colors) < 2:
    raise SystemExit('FAIL: Game Boy frame has only one colour')
if diff < 20:
    raise SystemExit('FAIL: two frames are identical (no animation)')
PY
}

STATUS=0

echo "== waiting for desktop and initramfs =="
wait_for "desktop: terminal window open" 200 || { echo "FAIL: desktop did not start" >&2; STATUS=1; }
wait_for "app: gb.elf" 60 || { echo "FAIL: gb.elf not preloaded" >&2; STATUS=1; }

if [ "$USE_F6" = 1 ]; then
  echo "== pressing F6 (GameBoy shortcut) =="
  press_f6
else
  echo "== clicking GameBoy launcher (ID 4) =="
  click 329 750
fi
if ! wait_for "gb: ROM geladen" 60; then
  echo "FAIL: GameBoy app did not report a loaded ROM" >&2
  STATUS=1
fi
if ! grep -aqF "gb: ROM /roms/tobu.gb (262144 bytes) an App uebergeben" "$SERIAL"; then
  echo "FAIL: ROM from /roms was not handed to the app" >&2
  STATUS=1
fi
# The desktop must not stall: five frames within 10 s prove the loop is alive.
if ! wait_for "gb: frame 5" 10; then
  echo "FAIL: GameBoy app did not produce 5 frames within 10 s" >&2
  STATUS=1
fi
grep -aF "gb: ROM" "$SERIAL" | tail -3

sleep 1.2
# Skip the intro: press Start (Enter) a few times, then let the game run.
for _ in 1 2 3 4 5; do
  python3 scripts/vnc-type.py "$VNC_PORT" "" >/dev/null || true
  sleep 0.45
done
sleep 4.0
shot "$OUT_ABS/screen-gb1.ppm" || STATUS=1
sleep 0.8
shot "$OUT_ABS/screen-gb2.ppm" || STATUS=1
check_frames || STATUS=1

echo "== waiting for fps log =="
sleep 5.5
FPS_LINE=$(grep -ao 'desktop: fps=[0-9]*' "$SERIAL" | tail -1)
echo "fps: ${FPS_LINE:-none}"
FPS=$(printf '%s' "$FPS_LINE" | sed 's/.*=//')
if [ -z "${FPS:-}" ] || [ "$FPS" -lt 20 ]; then
  echo "FAIL: measured fps below 20 (${FPS:-none})" >&2
  STATUS=1
fi

echo "----- serial log tail -----"
tr -d '\r' < "$SERIAL" | tail -50

if [ "$STATUS" -eq 0 ]; then
  echo "PASS: Game Boy runs from /roms/tobu.gb (screenshots: $OUT/screen-gb1.png, $OUT/screen-gb2.png, fps=$FPS)"
else
  echo "FAIL: see $SERIAL and $QEMU_LOG" >&2
fi
exit "$STATUS"
