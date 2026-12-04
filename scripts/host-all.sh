#!/usr/bin/env bash
# Foreground supervisor for the live dashboard (the server owns QEMU + screenshots).
# usage: scripts/host-all.sh
set -uo pipefail
cd "$(dirname "$0")/.."
exec python3 dashboard/server.py
