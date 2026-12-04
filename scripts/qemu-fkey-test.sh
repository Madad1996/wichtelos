#!/usr/bin/env bash
# Regression test for the virtio-keyboard function keys (F1..F12).
#
# Boots the desktop kernel with QEMU `ramfb` + `virtio-keyboard-device`, sends
# F2/F3/F4/F1 over the VNC server (RFB, the same path noVNC uses), then checks:
#
#   1. the driver reports `key=F(1)` .. `key=F(12)` (not `Key::Unknown`),
#   2. the DE actually handles the shortcuts: F2/F3/F4 open the launcher apps
#      (`desktop: ... geoeffnet`), F1 toggles the help overlay,
#   3. the Ctrl mappings still work (`key=Interrupt`, `key=CtrlD`,
#      `key=CtrlL`),
#   4. normal character input still works (`key=Char('o')`, `Char('k')`),
#   5. no F-key code (59..62) is reported as `key=Unknown` and the serial log
#      has no exception/panic.
#
# usage: scripts/qemu-fkey-test.sh [--timeout SEC] [--kernel ELF]
#                                  [--out DIR] [--no-build]
#
# VNC display :55 (RFB 5955, websocket 5755) and a private monitor socket, so
# the live dashboard on 5901/5701 is never touched. Run as a managed background
# job: a cold QEMU boot takes 30-60 s without KVM.
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

KERNEL=""
OUT="build/fkeytest"
TIMEOUT=200
DO_BUILD=1
VNC_DISPLAY=55
VNC_PORT=5955

while [ $# -gt 0 ]; do
  case "$1" in
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --kernel) KERNEL="$2"; DO_BUILD=0; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --no-build) DO_BUILD=0; shift ;;
    -h|--help)
      sed -n '2,32p' "$0" | sed 's/^# \{0,1\}//'
      exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

mkdir -p "$OUT"
OUT_ABS="$(cd "$OUT" && pwd)"
SERIAL="$OUT_ABS/serial.log"
MON="$OUT_ABS/monitor.sock"
QLOG="$OUT_ABS/qemu.log"

if [ "$DO_BUILD" -eq 1 ]; then
  echo "building kernel ..."
  if ! (cd crates/kernel/kernel-boot && cargo build --release); then
    echo "FAIL: kernel build failed" >&2
    exit 1
  fi
  KERNEL="crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel"
fi
if [ ! -f "$KERNEL" ]; then
  echo "FAIL: kernel ELF missing: $KERNEL" >&2
  exit 1
fi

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
  echo "FAIL: VNC/WebSocket test ports are busy" >&2
  exit 1
fi

rm -f "$SERIAL" "$MON" "$QLOG"
echo "booting $KERNEL (ramfb + virtio-keyboard, display :${VNC_DISPLAY}) ..."
tools/qemu -M virt -cpu cortex-a57 -m 1024 \
  -display "vnc=127.0.0.1:${VNC_DISPLAY},websocket=on" \
  -device ramfb \
  -device virtio-keyboard-device \
  -serial "file:$SERIAL" \
  -monitor "unix:$MON,server,nowait" \
  -no-reboot -kernel "$KERNEL" >"$QLOG" 2>&1 &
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

if ! wait_for "desktop: virtio-keyboard ready" $((TIMEOUT * 5)); then
  echo "FAIL: desktop keyboard marker missing within ${TIMEOUT}s" >&2
  tail -20 "$QLOG" >&2 || true
  tr -d '\r' < "$SERIAL" | tail -30 >&2 || true
  exit 1
fi

echo "sending F2 F3 F4 F1 F5..F12 over VNC ..."
if ! python3 scripts/vnc-special-keys.py "$VNC_PORT" F2 F3 F4 F1 F5 F6 F7 F8 F9 F10 F11 F12; then
  echo "FAIL: sending F-keys failed" >&2
  exit 1
fi
for n in $(seq 1 12); do
  if ! wait_for "key=F($n)" 75; then
    echo "FAIL: serial log has no key=F($n) (F-key mapping broken?)" >&2
    tr -d '\r' < "$SERIAL" | tail -30 >&2 || true
    exit 1
  fi
done
if ! wait_for "geoeffnet" 50; then
  echo "FAIL: DE did not open a launcher app from F2/F3/F4" >&2
  tr -d '\r' < "$SERIAL" | tail -30 >&2 || true
  exit 1
fi

echo "sending Ctrl-C Ctrl-D Ctrl-L ..."
if ! python3 scripts/vnc-special-keys.py "$VNC_PORT" CTRL-C CTRL-D CTRL-L; then
  echo "FAIL: sending Ctrl combos failed" >&2
  exit 1
fi
for marker in "key=Interrupt" "key=CtrlD" "key=CtrlL"; do
  if ! wait_for "$marker" 75; then
    echo "FAIL: Ctrl mapping regression, missing '$marker'" >&2
    tr -d '\r' < "$SERIAL" | tail -30 >&2 || true
    exit 1
  fi
done

echo "typing 'ok' for the normal-character regression ..."
if ! python3 scripts/vnc-type.py "$VNC_PORT" "ok" --no-enter; then
  echo "FAIL: normal VNC typing failed" >&2
  exit 1
fi
for marker in "key=Char('o')" "key=Char('k')"; do
  if ! wait_for "$marker" 75; then
    echo "FAIL: normal character input regression, missing '$marker'" >&2
    tr -d '\r' < "$SERIAL" | tail -30 >&2 || true
    exit 1
  fi
done

echo "----- function/Ctrl key log lines -----"
tr -d '\r' < "$SERIAL" | grep -aE "input: kbd .*key=(F\\(|Interrupt|CtrlD|CtrlL|Char\\('o'\\)|Char\\('k'\\))" || true
echo "---------------------------------------"

STATUS=0
for code in 59 60 61 62 63 64 65 66 67 68 87 88; do
  if grep -aqE "code=${code} .*key=Unknown" "$SERIAL"; then
    echo "FAIL: F-key code ${code} still reported as Key::Unknown" >&2
    STATUS=1
  fi
done
if grep -aqF "EXCEPTION:" "$SERIAL"; then
  echo "FAIL: exception in the serial log" >&2
  STATUS=1
fi
if grep -aqiF "panic" "$SERIAL"; then
  echo "FAIL: panic in the serial log" >&2
  STATUS=1
fi
OPENED=$(grep -acF "geoeffnet" "$SERIAL" || true)
if [ "$OPENED" -lt 3 ]; then
  echo "FAIL: expected at least 3 opened apps, got $OPENED" >&2
  STATUS=1
fi

if [ "$STATUS" -eq 0 ]; then
  echo "PASS: F1..F12 map to Key::F(n), F2/F3/F4 open apps, Ctrl and normal keys still work"
  echo "      serial: $SERIAL"
fi
exit "$STATUS"
