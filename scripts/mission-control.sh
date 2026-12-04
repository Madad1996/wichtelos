#!/usr/bin/env bash
# Start/stop the live dashboard + QEMU + screenshot grabber as detached process groups.
# usage: scripts/mission-control.sh {start|stop|status} [esp.img]
set -uo pipefail
cd "$(dirname "$0")/.."
RUN=.live/run
mkdir -p "$RUN" .live build

start_one() { # name command...
  local name="$1"; shift
  if [ -f "$RUN/$name.pid" ] && kill -0 "$(cat "$RUN/$name.pid")" 2>/dev/null; then
    echo "$name: already running (pid $(cat "$RUN/$name.pid"))"; return 0
  fi
  setsid nohup "$@" > ".live/$name.log" 2>&1 < /dev/null &
  echo $! > "$RUN/$name.pid"
  echo "$name: started (pid $!)"
}

stop_one() {
  local name="$1"
  if [ -f "$RUN/$name.pid" ]; then
    local pid; pid="$(cat "$RUN/$name.pid")"
    kill -- -"$pid" 2>/dev/null || kill "$pid" 2>/dev/null
    rm -f "$RUN/$name.pid"
    echo "$name: stopped"
  fi
}

case "${1:-}" in
  start)
    IMG="${2:-build/esp.img}"
    start_one dashboard python3 dashboard/server.py
    rm -f build/monitor.sock
    start_one qemu scripts/run-qemu.sh "$IMG" --live
    sleep 3
    start_one grab python3 dashboard/grab.py build/monitor.sock 1.5
    sleep 1
    curl -sf -o /dev/null http://127.0.0.1:8787/api/state && echo "dashboard: http://192.168.0.93:8787/"
    ;;
  stop)
    stop_one grab; stop_one qemu; stop_one dashboard
    ;;
  status)
    for n in dashboard qemu grab; do
      if [ -f "$RUN/$n.pid" ] && kill -0 "$(cat "$RUN/$n.pid")" 2>/dev/null; then
        echo "$n: running (pid $(cat "$RUN/$n.pid"))"
      else echo "$n: not running"; fi
    done
    ;;
  *) echo "usage: $0 {start|stop|status} [esp.img]" >&2; exit 2 ;;
esac
