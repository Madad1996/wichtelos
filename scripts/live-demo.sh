#!/usr/bin/env bash
# Start dashboard + boot QEMU in live mode + screenshot grabber.
# usage: scripts/live-demo.sh [esp.img]
set -uo pipefail
cd "$(dirname "$0")/.."
IMG="${1:-build/esp.img}"
mkdir -p .live build
# 1) dashboard
if ! curl -sf -o /dev/null http://127.0.0.1:8787/api/state; then
  nohup python3 dashboard/server.py > .live/dashboard.log 2>&1 &
  echo "dashboard started (pid $!)"
else
  echo "dashboard already running"
fi
# 2) qemu (live mode, VNC + monitor socket)
pkill -f "qemu-system-aarch64.*rkos" 2>/dev/null || true
nohup scripts/run-qemu.sh "$IMG" --live > .live/qemu.log 2>&1 &
echo "qemu started (pid $!)"
# 3) screenshot grabber
pkill -f "dashboard/grab.py" 2>/dev/null || true
nohup python3 dashboard/grab.py build/monitor.sock 1.5 > .live/grab.log 2>&1 &
echo "grabber started (pid $!)"
sleep 1
curl -sf -o /dev/null http://127.0.0.1:8787/api/state && echo "dashboard OK: http://192.168.0.93:8787/"
