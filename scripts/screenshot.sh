#!/usr/bin/env bash
# Periodically grab a screenshot from a running QEMU (monitor socket) into .live/screen.png.
# usage: scripts/screenshot.sh [monitor.sock] [interval_s] [--once] [--frames N] [--timeout S]
#   --once       grab one frame, then exit
#   --frames N   grab at most N frames, then exit
#   --timeout S  stop after S seconds (checked between frames)
# Without --once/--frames/--timeout it loops until the monitor socket disappears.
set -uo pipefail
cd "$(dirname "$0")/.."

ONCE=0
FRAMES=0
TIMEOUT=0
POS=()
while [ $# -gt 0 ]; do
  case "$1" in
    --once) ONCE=1; shift ;;
    --frames) FRAMES="${2:-}"; shift 2 ;;
    --frames=*) FRAMES="${1#*=}"; shift ;;
    --timeout) TIMEOUT="${2:-}"; shift 2 ;;
    --timeout=*) TIMEOUT="${1#*=}"; shift ;;
    -h|--help) sed -n '2,7p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) POS+=("$1"); shift ;;
  esac
done

case "$FRAMES" in ''|*[!0-9]*) echo "screenshot: --frames erwartet eine Zahl" >&2; exit 2 ;; esac
case "$TIMEOUT" in ''|*[!0-9]*) echo "screenshot: --timeout erwartet eine Zahl" >&2; exit 2 ;; esac
[ "$ONCE" = 1 ] && [ "$FRAMES" = 0 ] && FRAMES=1

SOCK="${POS[0]:-build/monitor.sock}"
IV="${POS[1]:-2}"
mkdir -p .live
START=$SECONDS
COUNT=0
while [ -S "$SOCK" ]; do
  if [ "$TIMEOUT" -gt 0 ] && [ $((SECONDS - START)) -ge "$TIMEOUT" ]; then
    break
  fi
  {
    printf 'screendump .live/screen.ppm\n'
    sleep 0.4
  } | socat - UNIX-CONNECT:"$SOCK" >/dev/null 2>&1
  if [ -f .live/screen.ppm ]; then
    if command -v convert >/dev/null 2>&1; then
      convert .live/screen.ppm .live/screen.png 2>/dev/null || cp .live/screen.ppm .live/screen.png
    else
      cp .live/screen.ppm .live/screen.png
    fi
    rm -f .live/screen.ppm
  fi
  COUNT=$((COUNT + 1))
  if [ "$FRAMES" -gt 0 ] && [ "$COUNT" -ge "$FRAMES" ]; then
    break
  fi
  sleep "$IV"
done
