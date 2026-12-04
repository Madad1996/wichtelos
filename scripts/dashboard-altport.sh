#!/usr/bin/env bash
# Start a second dashboard instance on another port (if 8787 is taken).
set -euo pipefail
cd "$(dirname "$0")/.."
PORT="${1:-8788}"
RKOS_DASH_PORT="$PORT" setsid nohup python3 dashboard/server.py > ".live/dashboard-$PORT.log" 2>&1 < /dev/null &
echo "dashboard on http://192.168.0.93:$PORT/"
