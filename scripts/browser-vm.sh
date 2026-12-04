#!/usr/bin/env bash
# Start a QEMU instance that serves the rkos ESP over VNC *and* WebSocket VNC
# for the browser (noVNC).  This is the standalone counterpart to
# dashboard/server.py's supervisor; both use the same QEMU command shape.
#
# usage:
#   scripts/browser-vm.sh                 # start (background), print URL
#   scripts/browser-vm.sh --stop          # stop the instance from the pid file
#   scripts/browser-vm.sh --status        # print pid/ports, exit 0 if running
#
# Ports and paths (all overridable):
#   RKOS_VM_VNC_PORT   RFB port                  default 5901
#   RKOS_VM_WS_PORT    WebSocket VNC port        default 5701
#   RKOS_VM_ESP        source ESP                default build/esp.img
#   RKOS_VM_ESP_COPY   browser ESP copy          default build/esp-browser.img
#   RKOS_VM_VARS_COPY  browser NVRAM copy        default build/vars-browser.fd
#   RKOS_VM_MONITOR    HMP socket                default build/monitor-browser.sock
#   RKOS_VM_SERIAL     serial log                default .live/serial.log
#   RKOS_VM_LOG        QEMU stdout/stderr        default .live/vm.log
#   RKOS_VM_PID        pid file                  default .live/run/browser-vm.pid
#
# QEMU derives the WebSocket port from the VNC display (ws = rfb - 200), so the
# two ports must agree.  The script refuses to start instead of printing a URL
# that cannot work.
#
# This script never touches the live dashboard process on :8787 or the live
# QEMU on :5901 unless you explicitly point it at those ports and that QEMU is
# already gone.  A busy port is an error, not something to kill.
set -uo pipefail
cd "$(dirname "$0")/.."
ROOT="$(pwd)"

VNC_PORT="${RKOS_VM_VNC_PORT:-5901}"
WS_PORT="${RKOS_VM_WS_PORT:-5701}"
ESP="${RKOS_VM_ESP:-build/esp.img}"
ESP_COPY="${RKOS_VM_ESP_COPY:-build/esp-browser.img}"
VARS_COPY="${RKOS_VM_VARS_COPY:-build/vars-browser.fd}"
MONITOR="${RKOS_VM_MONITOR:-build/monitor-browser.sock}"
SERIAL="${RKOS_VM_SERIAL:-.live/serial.log}"
LOG="${RKOS_VM_LOG:-.live/vm.log}"
PIDFILE="${RKOS_VM_PID:-.live/run/browser-vm.pid}"
DASH_PORT="${RKOS_DASH_PORT:-8787}"

usage() {
  sed -n '2,30p' "$0" | sed 's/^# \{0,1\}//'
}

stop_vm() {
  if [ ! -f "$PIDFILE" ]; then
    echo "browser-vm: not running (no $PIDFILE)"
    exit 0
  fi
  local pid
  pid="$(cat "$PIDFILE" 2>/dev/null || true)"
  if [ -z "$pid" ] || ! kill -0 "$pid" 2>/dev/null; then
    echo "browser-vm: stale pid file ($pid), removing"
    rm -f "$PIDFILE"
    exit 0
  fi
  if [ -r "/proc/$pid/cmdline" ] && ! tr '\0' ' ' <"/proc/$pid/cmdline" | grep -q 'qemu-system-aarch64'; then
    echo "browser-vm: pid $pid is not QEMU (stale pid file), removing"
    rm -f "$PIDFILE"
    exit 0
  fi
  echo "browser-vm: stopping pid $pid"
  # QEMU was started with setsid(), so its pid is the process-group id.
  kill -TERM -- "-$pid" 2>/dev/null || kill -TERM "$pid" 2>/dev/null || true
  for _ in $(seq 1 50); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.1
  done
  if kill -0 "$pid" 2>/dev/null; then
    echo "browser-vm: SIGTERM ignored, killing pid $pid"
    kill -KILL -- "-$pid" 2>/dev/null || kill -KILL "$pid" 2>/dev/null || true
  fi
  rm -f "$PIDFILE"
  [ -S "$MONITOR" ] && rm -f "$MONITOR"
  echo "browser-vm: stopped"
}

status_vm() {
  local pid=""
  [ -f "$PIDFILE" ] && pid="$(cat "$PIDFILE" 2>/dev/null || true)"
  if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
    echo "browser-vm: running pid=$pid rfb=$VNC_PORT ws=$WS_PORT"
    return 0
  fi
  echo "browser-vm: not running"
  return 1
}

ACTION=start
while [ $# -gt 0 ]; do
  case "$1" in
    --stop) stop_vm; exit 0 ;;
    --status) status_vm; exit $? ;;
    -h|--help) usage; exit 0 ;;
    *) echo "browser-vm: unknown argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done

case "$VNC_PORT$WS_PORT" in
  *[!0-9]*) echo "browser-vm: ports must be numeric (vnc=$VNC_PORT ws=$WS_PORT)" >&2; exit 2 ;;
esac
DISPLAY_NUM=$((VNC_PORT - 5900))
DERIVED_WS=$((VNC_PORT - 200))
if [ "$VNC_PORT" -lt 5900 ] || [ "$VNC_PORT" -gt 5999 ]; then
  echo "browser-vm: RKOS_VM_VNC_PORT must be 5900..5999 (got $VNC_PORT)" >&2
  exit 2
fi
if [ "$WS_PORT" -ne "$DERIVED_WS" ]; then
  echo "browser-vm: QEMU websocket port is always vnc-200: rfb=$VNC_PORT -> ws=$DERIVED_WS, but ws=$WS_PORT was requested" >&2
  exit 2
fi
[ -x tools/qemu ] || { echo "browser-vm: missing tools/qemu" >&2; exit 1; }
[ -f tools/firmware/AAVMF_CODE.fd ] || { echo "browser-vm: missing tools/firmware/AAVMF_CODE.fd" >&2; exit 1; }
[ -f tools/firmware/AAVMF_VARS.fd ] || { echo "browser-vm: missing tools/firmware/AAVMF_VARS.fd" >&2; exit 1; }
[ -f "$ESP" ] || { echo "browser-vm: missing ESP image $ESP (run scripts/build-esp.sh)" >&2; exit 1; }

mkdir -p build .live/run "$(dirname "$LOG")" "$(dirname "$SERIAL")" "$(dirname "$PIDFILE")"

# Refuse to start on top of another QEMU/dashboard listener.
if ! python3 - "$WS_PORT" "$VNC_PORT" <<'PY'
import socket, sys
ports = [int(p) for p in sys.argv[1:]]
for port in ports:
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.settimeout(0.25)
    busy = s.connect_ex(("127.0.0.1", port)) == 0
    s.close()
    if busy:
        print(f"port {port} is already in use", file=sys.stderr)
        sys.exit(1)
PY
then
  echo "browser-vm: refusing to start: ws=$WS_PORT or rfb=$VNC_PORT is busy" >&2
  exit 1
fi

# A stale monitor socket from a dead QEMU is harmless to remove; a live one is
# owned by another process and must not be clobbered.
if [ -S "$MONITOR" ]; then
  if python3 - "$MONITOR" <<'PY'
import socket, sys
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(0.2)
try:
    s.connect(sys.argv[1])
except OSError:
    sys.exit(1)
finally:
    s.close()
sys.exit(0)
PY
  then
    echo "browser-vm: monitor socket $MONITOR is already in use" >&2
    exit 1
  fi
  rm -f "$MONITOR"
fi

# Copy the ESP (QEMU keeps the source locked while the live VM is running) and
# give the browser VM fresh NVRAM.
if [ "$ESP" -nt "$ESP_COPY" ] || [ ! -f "$ESP_COPY" ] || \
   [ "$(stat -c%s "$ESP" 2>/dev/null || echo 0)" != "$(stat -c%s "$ESP_COPY" 2>/dev/null || echo 0)" ]; then
  echo "browser-vm: copying $ESP -> $ESP_COPY"
  if ! cp -f "$ESP" "$ESP_COPY.tmp"; then
    rm -f "$ESP_COPY.tmp"
    echo "browser-vm: ESP copy failed; is the source locked?" >&2
    exit 1
  fi
  mv -f "$ESP_COPY.tmp" "$ESP_COPY"
fi
cp -f tools/firmware/AAVMF_VARS.fd "$VARS_COPY.tmp" && mv -f "$VARS_COPY.tmp" "$VARS_COPY" || {
  echo "browser-vm: VARS copy failed" >&2; exit 1
}

: >>"$LOG"
setsid tools/qemu \
  -M virt -cpu cortex-a57 -smp 2 -m "${RKOS_RAM:-4096}" \
  -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
  -drive if=pflash,format=raw,unit=1,file="$VARS_COPY" \
  -drive format=raw,file="$ESP_COPY",if=none,id=esp \
  -device virtio-blk-device,drive=esp \
  -device virtio-keyboard-device \
  -device virtio-tablet-device \
  -device ramfb \
  -display "vnc=0.0.0.0:${DISPLAY_NUM},websocket=on" \
  -monitor "unix:${MONITOR},server,nowait" \
  -serial "file:${SERIAL}" \
  >>"$LOG" 2>&1 < /dev/null &
PID=$!
echo "$PID" >"$PIDFILE"

READY=0
for _ in $(seq 1 60); do
  if ! kill -0 "$PID" 2>/dev/null; then
    echo "browser-vm: QEMU exited during startup; last log lines:" >&2
    tail -n 15 "$LOG" >&2
    rm -f "$PIDFILE"
    exit 1
  fi
  if python3 - "$WS_PORT" "$VNC_PORT" <<'PY'
import socket, sys
ok = True
for port in (int(p) for p in sys.argv[1:]):
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    s.settimeout(0.2)
    if s.connect_ex(("127.0.0.1", port)) != 0:
        ok = False
    s.close()
    if not ok:
        break
sys.exit(0 if ok else 1)
PY
  then READY=1; break; fi
  sleep 0.2
done

if [ "$READY" != 1 ]; then
  echo "browser-vm: QEMU is running (pid $PID) but ports are not open yet; see $LOG" >&2
  kill -TERM -- "-$PID" 2>/dev/null || kill -TERM "$PID" 2>/dev/null || true
  rm -f "$PIDFILE"
  exit 1
fi

HOST="${RKOS_HOST:-$(hostname -I 2>/dev/null | awk '{print $1}')}"
[ -n "$HOST" ] || HOST=127.0.0.1
echo "browser-vm: running pid=$PID"
echo "  VNC (RFB):     ${HOST}:${VNC_PORT}  (display :${DISPLAY_NUM})"
echo "  WebSocket:     ws://${HOST}:${WS_PORT}/"
echo "  Dashboard VM:  http://${HOST}:${DASH_PORT}/vm"
echo "  log:           $LOG"
echo "  stop:          scripts/browser-vm.sh --stop"
