#!/usr/bin/env bash
# Exact-pixel calibration test for the virtio-tablet mouse driver.
#
# Boots a small linux-abi package whose /system/start is the input-test program
# (reads /dev/input0, prints every 8-byte record), attaches ramfb +
# virtio-keyboard + virtio-tablet and sends three absolute RFB positions over a
# *direct* VNC connection (no browser/noVNC viewport scaling):
#
#   (100,100)  -> record Move 100,100  and `input: mouse move x=100 y=100`
#   (500,500)  -> record Move 500,500  and `input: mouse move x=500 y=500`
#   (1000,700) -> record Move 1000,700 and `input: mouse move x=1000 y=700`
#
# It also checks the throttled debug line
# `input: abs raw=(..) range=(..) screen=(..) -> px=(..)`.
#
# This is the regression test for "exactly one scaling": virtio_mouse converts
# the device range 0..32767 to pixels once (with rounding), the wire Move record
# carries those pixels, and de-bin's decoder does not scale them again.
#
# usage: scripts/mouse-abs-test.sh [--timeout SEC] [--out DIR] [--no-build]
# Run as a managed background job (cold build + boot takes 1-3 min).
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

OUT=build/abstest
TIMEOUT=120
DO_BUILD=1
VNC_DISPLAY=59
VNC_PORT=5959

while [ $# -gt 0 ]; do
  case "$1" in
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --no-build) DO_BUILD=0; shift ;;
    -h|--help) sed -n '2,28p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

mkdir -p "$OUT"
OUT_ABS="$(cd "$OUT" && pwd)"
SERIAL="$OUT_ABS/serial.log"
QLOG="$OUT_ABS/qemu.log"
ESP="$OUT_ABS/esp.img"
KERNEL="$OUT_ABS/target/aarch64-unknown-none/release/rkos-kernel"
EFI="crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi"

if [ "$DO_BUILD" -eq 1 ]; then
  echo "building input-test package + kernel + ESP ..."
  rustc --target aarch64-unknown-linux-musl -O -C panic=abort -C strip=symbols \
    -C linker=aarch64-linux-gnu-gcc -o "$OUT_ABS/input-test" \
    crates/usermode/testdata/input-test.rs || { echo "FAIL: input-test build" >&2; exit 1; }
  if [ ! -f "$EFI" ]; then
    (cd crates/bootloader && cargo build --release) || { echo "FAIL: bootloader build" >&2; exit 1; }
  fi
  (cd crates/kernel/kernel-boot && CARGO_TARGET_DIR="$OUT_ABS/target" cargo build --release) || {
    echo "FAIL: kernel build" >&2; exit 1; }
  rm -rf "$OUT_ABS/root"; mkdir -p "$OUT_ABS/root/system"
  cp "$OUT_ABS/input-test" "$OUT_ABS/root/system/start"
  (cd crates/pkg && cargo build --release --quiet --bin rkos-pkg-build) || {
    echo "FAIL: pkg tool build" >&2; exit 1; }
  crates/pkg/target/release/rkos-pkg-build --out "$OUT_ABS/system.rkos" "$OUT_ABS/root" || {
    echo "FAIL: package build" >&2; exit 1; }
  scripts/build-esp.sh "$EFI" "$ESP" 64 "$KERNEL" "$OUT_ABS/system.rkos" >/dev/null || {
    echo "FAIL: ESP build" >&2; exit 1; }
fi
if [ ! -f "$ESP" ]; then echo "FAIL: ESP missing: $ESP" >&2; exit 1; fi

if ! python3 - "$VNC_PORT" <<'PY'
import socket, sys
s = socket.socket()
try:
    s.bind(("127.0.0.1", int(sys.argv[1])))
except OSError:
    print("VNC port busy", file=sys.stderr); sys.exit(1)
finally:
    s.close()
PY
then echo "FAIL: VNC port ${VNC_PORT} busy" >&2; exit 1; fi

cp -f tools/firmware/AAVMF_VARS.fd "$OUT_ABS/vars.fd"
rm -f "$SERIAL" "$QLOG"
echo "booting $ESP (virtio-tablet, input-test as /system/start, display :${VNC_DISPLAY}) ..."
tools/qemu -M virt -cpu cortex-a57 -smp 2 -m 4096 \
  -display "vnc=127.0.0.1:${VNC_DISPLAY},websocket=on" \
  -device ramfb -device virtio-keyboard-device -device virtio-tablet-device \
  -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
  -drive if=pflash,format=raw,unit=1,file="$OUT_ABS/vars.fd" \
  -drive format=raw,file="$ESP",if=none,id=esp,readonly=on \
  -device virtio-blk-device,drive=esp \
  -serial "file:$SERIAL" -no-reboot >"$QLOG" 2>&1 &
QPID=$!
cleanup() { kill "$QPID" 2>/dev/null; wait "$QPID" 2>/dev/null; }
trap cleanup EXIT INT TERM

wait_for() {
  local pattern="$1" limit="${2:-1000}" waited=0
  while [ "$waited" -lt "$limit" ]; do
    grep -aqF -- "$pattern" "$SERIAL" 2>/dev/null && return 0
    kill -0 "$QPID" 2>/dev/null || return 1
    sleep 0.2; waited=$((waited + 1))
  done
  return 1
}

if ! wait_for "input-test: waiting" $((TIMEOUT * 5)); then
  echo "FAIL: input-test did not start" >&2
  tr -d '\r' < "$SERIAL" | tail -30 >&2 || true
  exit 1
fi
sleep 0.5

# Separate connections with >250 ms spacing: the driver logs moves at most
# every 250 ms, so each position gets its own log line.
for position in "100 100" "500 500" "1000 700"; do
  set -- $position
  echo "pointer -> ($1,$2)"
  python3 scripts/vnc-mouse.py "$VNC_PORT" "$1" "$2" 0 >/dev/null || {
    echo "FAIL: VNC pointer injection failed" >&2; exit 1; }
  sleep 0.6
done
sleep 1

FAIL=0
check() {
  if grep -aqF -- "$1" "$SERIAL"; then echo "PASS: $2"; else
    echo "FAIL: $2 (missing '$1')" >&2; FAIL=1; fi
}
check "input: mouse move x=100 y=100" "(100,100) logged exactly"
check "input: mouse move x=500 y=500" "(500,500) logged exactly"
check "input: mouse move x=1000 y=700" "(1000,700) logged exactly"
check "rec kind=2 flags=0x11 code=0 value=0x640064" "wire Move (100,100)"
check "rec kind=2 flags=0x11 code=0 value=0x1f401f4" "wire Move (500,500)"
check "rec kind=2 flags=0x11 code=0 value=0x2bc03e8" "wire Move (1000,700)"
check "input: abs raw=(3199,4266) range=(0..32767,0..32767) screen=(1024,768) -> px=(100,100)" \
  "raw (3199,4266) -> pixel (100,100)"
check "input: abs raw=(15999,21332) range=(0..32767,0..32767) screen=(1024,768) -> px=(500,500)" \
  "raw (15999,21332) -> pixel (500,500)"

echo "--- serial evidence ---"
tr -d '\r\000' < "$SERIAL" | grep -aE "input: abs|input: mouse move|rec kind=2" | tail -12 || true
if [ "$FAIL" -ne 0 ]; then
  echo "FAIL: mouse calibration test" >&2
  exit 1
fi
echo "PASS: virtio-tablet maps absolute positions 1:1 to pixels"
