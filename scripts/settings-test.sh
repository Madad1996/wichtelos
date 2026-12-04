#!/usr/bin/env bash
# End-to-end test: Settings app, `/disk/rkos/settings.conf` persistence.
#
# Boot 1: open Einstellungen via F12 start menu, change theme/accent/clock/
#         timezone/date, press S, verify the file on the host FAT image.
# Boot 2: same disk image, open the app again, verify the saved values are
#         shown and that the status says "Konfiguration geladen".
#
# usage: scripts/settings-test.sh [--out DIR] [--no-build] [--esp IMG] [--image FILE]
# Artifacts: build/settings-test/, build/settings.png, build/settings-reboot.png
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

OUT=build/settings-test
IMG=build/settings-disk.img
ESP=build/esp-settings-test.img
DO_BUILD=1
TIMEOUT=240
while [ $# -gt 0 ]; do
  case "$1" in
    --out) OUT="$2"; shift 2 ;;
    --image) IMG="$2"; shift 2 ;;
    --esp) ESP="$2"; DO_BUILD=0; shift 2 ;;
    --no-build) DO_BUILD=0; shift ;;
    -h|--help) sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done
mkdir -p "$OUT" "$(dirname "$IMG")"
OUT_ABS="$(pwd)/$OUT"
IMG_ABS="$(cd "$(dirname "$IMG")" && pwd)/$(basename "$IMG")"

if [ "$DO_BUILD" = 1 ]; then
  echo "== building kernel/bootloader/apps/ESP =="
  (cd crates/kernel/kernel-boot && cargo build --release) || exit 1
  (cd crates/bootloader && cargo build --release) || exit 1
  scripts/build-apps.sh >/dev/null || exit 1
  scripts/build-esp.sh \
    crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi \
    "$ESP" 64 \
    crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel \
    >/dev/null || exit 1
fi
[ -f "$ESP" ] || { echo "FAIL: ESP missing: $ESP" >&2; exit 1; }

# Fresh 32 MiB FAT32 data image for the persistence test.
if command -v mkfs.vfat >/dev/null 2>&1; then MKFS=mkfs.vfat; else MKFS=mkfs.fat; fi
rm -f "$IMG_ABS"
dd if=/dev/zero of="$IMG_ABS" bs=1M count=32 status=none
"$MKFS" -F 32 -n RKOSDATA "$IMG_ABS" >/dev/null 2>&1 || { echo "FAIL: mkfs" >&2; exit 1; }

# Seed theme=classic: the live label bug was classic --Right--> "Orchis Dark"
# while the file said orchis-light. The app must show "Orchis Light".
SEED="$OUT_ABS/seed-settings.conf"
cat > "$SEED" <<'CONF'
theme=classic
accent=#7c6cf5
utc_offset_minutes=60
timezone_label=CET
clock_24h=1
show_seconds=0
show_date=0
CONF
mmd -i "$IMG_ABS" ::/rkos >/dev/null 2>&1 || true
mcopy -i "$IMG_ABS" "$SEED" ::/rkos/settings.conf >/dev/null 2>&1 || {
  echo "FAIL: could not seed settings.conf" >&2; exit 1;
}

cp tools/firmware/AAVMF_VARS.fd "$OUT_ABS/vars.fd"

VNC_PORT=$((5980 + RANDOM % 10))
while ss -ltn 2>/dev/null | grep -q ":${VNC_PORT} "; do VNC_PORT=$((VNC_PORT + 1)); done
VNC_DISPLAY=$((VNC_PORT - 5900))
MON="$OUT_ABS/monitor.sock"
SERIAL="$OUT_ABS/serial.log"
QPID=""

stop_qemu() {
  if [ -n "$QPID" ] && kill -0 "$QPID" 2>/dev/null; then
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
    kill "$QPID" 2>/dev/null
    wait "$QPID" 2>/dev/null
    QPID=""
  fi
}
cleanup() { stop_qemu; }
trap cleanup EXIT

wait_for() {
  local pattern="$1" limit="${2:-120}" start=$SECONDS
  while [ $((SECONDS - start)) -lt "$limit" ]; do
    grep -aqF -- "$pattern" "$SERIAL" 2>/dev/null && return 0
    [ -n "$QPID" ] && ! kill -0 "$QPID" 2>/dev/null && return 1
    sleep 0.2
  done
  return 1
}

send_keys() {
  local keys="$1"
  python3 - "$VNC_PORT" "$keys" <<'PY'
import socket, struct, sys, time

def rx(s, n):
    buf = b""
    while len(buf) < n:
        chunk = s.recv(n - len(buf))
        if not chunk:
            raise SystemExit("connection closed")
        buf += chunk
    return buf

port, keys = int(sys.argv[1]), sys.argv[2]
s = socket.create_connection(("127.0.0.1", port), timeout=5)
s.settimeout(5)
rx(s, 12); s.sendall(b"RFB 003.008\n")
n = rx(s, 1)[0]; types = rx(s, n)
if 1 not in types:
    raise SystemExit("no no-auth")
s.sendall(b"\x01"); rx(s, 4); s.sendall(b"\x01")
rx(s, 20); n = struct.unpack(">I", rx(s, 4))[0]; rx(s, n)
for item in keys.split(","):
    code = int(item, 0)
    for down in (1, 0):
        s.sendall(struct.pack(">BBHI", 4, down, 0, code))
        time.sleep(0.04)
    time.sleep(0.05)
time.sleep(0.2)
s.close()
PY
}

shot() {
  local path="$1"
  python3 - "$MON" "$path" <<'PY'
import socket, sys, time
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(3)
s.connect(sys.argv[1])
time.sleep(0.2)
s.sendall(f"screendump {sys.argv[2]}\n".encode())
time.sleep(0.9)
s.close()
PY
  [ -s "$path" ] || { echo "FAIL: screendump missing: $path" >&2; return 1; }
  convert "$path" "${path%.ppm}.png" 2>/dev/null || cp "$path" "${path%.ppm}.png"
}

boot_de() {
  rm -f "$SERIAL" "$MON"
  tools/qemu -M virt -cpu cortex-a57 -smp 2 -m 4096 \
    -display "vnc=127.0.0.1:${VNC_DISPLAY}" \
    -monitor "unix:${MON},server,nowait" \
    -serial "file:${SERIAL}" \
    -device ramfb -device virtio-keyboard-device -device virtio-tablet-device \
    -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
    -drive if=pflash,format=raw,unit=1,file="$OUT_ABS/vars.fd" \
    -drive format=raw,file="$ESP",if=none,id=esp,readonly=on \
    -device virtio-blk-device,drive=esp \
    -drive format=raw,file="$IMG_ABS",if=none,id=data \
    -device virtio-blk-device,drive=data \
    > "$OUT_ABS/qemu.log" 2>&1 &
  QPID=$!
  wait_for "desktop: terminal window open" 180 || return 1
  wait_for "settings.elf" 60 || true
  sleep 0.5
}

open_settings() {
  # F12 opens the start menu; Down x4 selects "Einstellungen"; Enter opens.
  send_keys "0xFFC9"       # F12
  sleep 0.4
  send_keys "0xFF54,0xFF54,0xFF54,0xFF54"  # Down x4
  sleep 0.2
  send_keys "0xFF0D"       # Enter
  wait_for "settings: Fenster offen" 30 || wait_for "eingebaute Einstellungen" 10
}

STATUS=0
echo "== boot 1: change and save =="
boot_de || { echo "FAIL: boot 1 desktop" >&2; exit 1; }
open_settings || { echo "FAIL: settings window did not open" >&2; STATUS=1; }
sleep 1
shot "$OUT_ABS/settings-before.ppm" || STATUS=1
# Theme classic, accent Blau, clock 12h, seconds on, CEST, date on.
send_keys "0xFF53"                                   # Right: theme
sleep 0.1
send_keys "0xFF54,0xFF53"                            # Down, Right: accent
send_keys "0xFF54,0xFF53"                            # Down, Right: clock
send_keys "0xFF54,0xFF53"                            # Down, Right: seconds
send_keys "0xFF54,0xFF53"                            # Down, Right: timezone CEST
send_keys "0xFF54,0xFF53"                            # Down, Right: date
sleep 0.2
send_keys "0x73"                                     # S: save
sleep 1.2
shot "$OUT_ABS/settings.ppm" || STATUS=1
if ! python3 scripts/screenshot-text.py "$OUT_ABS/settings.ppm" "Orchis Light" --dark-text --threshold 250 >/dev/null 2>&1; then
  echo "FAIL: after Right from classic the app does not show 'Orchis Light'" >&2
  STATUS=1
fi
cp "$OUT_ABS/settings.png" build/settings.png 2>/dev/null || true
stop_qemu
sleep 0.5

echo "== host check of the FAT image =="
if ! mtype -i "$IMG_ABS" ::/rkos/settings.conf > "$OUT_ABS/settings.conf.host"; then
  echo "FAIL: /rkos/settings.conf missing on the data disk" >&2
  STATUS=1
else
  cat "$OUT_ABS/settings.conf.host"
  grep -q '^theme=orchis-light$' "$OUT_ABS/settings.conf.host" || STATUS=1
  grep -q '^accent=#4f9cf9$' "$OUT_ABS/settings.conf.host" || STATUS=1
  grep -q '^utc_offset_minutes=120$' "$OUT_ABS/settings.conf.host" || STATUS=1
  grep -q '^timezone_label=CEST$' "$OUT_ABS/settings.conf.host" || STATUS=1
  grep -q '^clock_24h=false$' "$OUT_ABS/settings.conf.host" || STATUS=1
  grep -q '^show_seconds=true$' "$OUT_ABS/settings.conf.host" || STATUS=1
  grep -q '^show_date=1$' "$OUT_ABS/settings.conf.host" || STATUS=1
  grep -q '^display_width=1024$' "$OUT_ABS/settings.conf.host" || STATUS=1
  grep -q '^display_height=768$' "$OUT_ABS/settings.conf.host" || STATUS=1
  [ "$STATUS" -eq 0 ] || echo "FAIL: persisted file content mismatch" >&2
fi

echo "== boot 2: values must be loaded again =="
boot_de || { echo "FAIL: boot 2 desktop" >&2; exit 1; }
open_settings || { echo "FAIL: settings window did not open on reboot" >&2; STATUS=1; }
sleep 1
shot "$OUT_ABS/settings-reboot.ppm" || STATUS=1
cp "$OUT_ABS/settings-reboot.png" build/settings-reboot.png 2>/dev/null || true
for text in "Konfiguration geladen" "Orchis Light" "Blau" "CEST" "12h" "Anzeige" "1024x768"; do
  if ! python3 scripts/screenshot-text.py "$OUT_ABS/settings-reboot.ppm" "$text" --dark-text --threshold 250 >/dev/null 2>&1; then
    echo "FAIL: reboot screenshot misses '$text'" >&2
    STATUS=1
  fi
done
stop_qemu

echo "----- serial tail (boot 2) -----"
tr -d '\r' < "$SERIAL" | tail -25

if [ "$STATUS" -eq 0 ]; then
  echo "PASS: settings saved and restored (screenshots: build/settings.png, build/settings-reboot.png)"
else
  echo "FAIL: see $OUT_ABS/serial.log" >&2
fi
exit "$STATUS"
