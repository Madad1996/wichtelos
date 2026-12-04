#!/usr/bin/env bash
# Start one isolated QEMU instance per agent (512 MiB RAM, own VNC port,
# own serial log, own monitor socket, own copy of the ESP image).
#
# usage:
#   scripts/agent-vm.sh start   <agent> [esp-image] [--fresh]
#   scripts/agent-vm.sh stop    <agent>
#   scripts/agent-vm.sh status  [agent]
#   scripts/agent-vm.sh shot    <agent> [out.png]
#   scripts/agent-vm.sh key     <agent> <key-name>
#   scripts/agent-vm.sh type    <agent> <text>
#   scripts/agent-vm.sh click   <agent> <x> <y>
#   scripts/agent-vm.sh shell   <agent>          # prints export lines
#
# Set RKOS_AGENT_DATA=<fat32.img> to attach a writable data disk (/disk) as
# second virtio-blk; it is copied to build/agents/<agent>/data.img first.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
QEMU="${QEMU:-$ROOT/tools/qemu}"
BASE_ESP="${RKOS_AGENT_BASE_ESP:-$ROOT/build/esp.img}"
RAM="${RKOS_AGENT_RAM:-512}"
AGENTS_DIR="$ROOT/build/agents"
PORTS_FILE="$AGENTS_DIR/ports"

die() { echo "error: $*" >&2; exit 1; }

agent_dir() { echo "$AGENTS_DIR/$1"; }
port_file() { echo "$AGENTS_DIR/$1/vnc-port"; }
serial_file() { echo "$AGENTS_DIR/$1/serial.log"; }
monitor_file() { echo "$AGENTS_DIR/$1/monitor.sock"; }

alloc_port() {
  mkdir -p "$AGENTS_DIR"
  touch "$PORTS_FILE"
  local port
  for port in $(seq 5902 5999); do
    if ! grep -qx "$port" "$PORTS_FILE" 2>/dev/null && ! ss -ltn 2>/dev/null | grep -q ":$port "; then
      echo "$port" >> "$PORTS_FILE"
      echo "$port"
      return 0
    fi
  done
  die "no free VNC port (5902-5999)"
}

release_port() {
  local port="$1"
  [ -n "$port" ] || return 0
  grep -vx "$port" "$PORTS_FILE" > "$PORTS_FILE.tmp" 2>/dev/null || true
  mv "$PORTS_FILE.tmp" "$PORTS_FILE" 2>/dev/null || true
}

cmd_start() {
  local agent="${1:?agent name}" esp="${2:-$BASE_ESP}" fresh="${3:-}"
  local dir; dir="$(agent_dir "$agent")"
  mkdir -p "$dir"
  if [ -f "$dir/pid" ] && kill -0 "$(cat "$dir/pid")" 2>/dev/null; then
    echo "agent '$agent' already running (pid $(cat "$dir/pid"), vnc $(cat "$(port_file "$agent")"))"
    return 0
  fi
  [ -x "$QEMU" ] || die "qemu not found: $QEMU"
  [ -f "$esp" ] || die "ESP image not found: $esp"
  if [ "$fresh" = "--fresh" ] || [ ! -f "$dir/esp.img" ]; then
    cp "$esp" "$dir/esp.img"
  fi
  cp "$ROOT/tools/firmware/AAVMF_VARS.fd" "$dir/vars.fd"
  # Optional writable FAT data disk (/disk): RKOS_AGENT_DATA=<image>.
  # The image is copied into the agent dir once (like the ESP) so tests never
  # write into a shared build image; pass --fresh to refresh it.
  local data_args=()
  local data="${RKOS_AGENT_DATA:-}"
  if [ -n "$data" ]; then
    [ -f "$data" ] || die "data disk not found: $data"
    if [ "$fresh" = "--fresh" ] || [ ! -f "$dir/data.img" ]; then
      cp "$data" "$dir/data.img"
    fi
    data_args=(-drive "format=raw,file=$dir/data.img,if=none,id=data"
               -device "virtio-blk-device,drive=data")
  fi
  local port; port="$(alloc_port)"
  echo "$port" > "$(port_file "$agent")"
  : > "$(serial_file "$agent")"
  rm -f "$(monitor_file "$agent")"
  "$QEMU" -M virt -cpu cortex-a57 -smp 2 -m "$RAM" \
    -display "vnc=127.0.0.1:$((port - 5900))" \
    -monitor "unix:$(monitor_file "$agent"),server,nowait" \
    -serial "file:$(serial_file "$agent")" \
    -device ramfb \
    -device virtio-keyboard-device \
    -device virtio-tablet-device \
    -drive if=pflash,format=raw,unit=0,file="$ROOT/tools/firmware/AAVMF_CODE.fd",readonly=on \
    -drive if=pflash,format=raw,unit=1,file="$dir/vars.fd" \
    -drive format=raw,file="$dir/esp.img",if=none,id=esp,readonly=on \
    -device virtio-blk-device,drive=esp \
    "${data_args[@]}" \
    > "$dir/qemu.log" 2>&1 &
  echo $! > "$dir/pid"
  echo "agent '$agent' started: pid $(cat "$dir/pid") vnc 127.0.0.1:$port serial $(serial_file "$agent")"
}

cmd_stop() {
  local agent="${1:?agent name}" dir; dir="$(agent_dir "$agent")"
  if [ -f "$dir/pid" ]; then
    kill "$(cat "$dir/pid")" 2>/dev/null || true
    sleep 0.3
    kill -9 "$(cat "$dir/pid")" 2>/dev/null || true
    rm -f "$dir/pid"
  fi
  release_port "$(cat "$(port_file "$agent")" 2>/dev/null || true)"
  rm -f "$(port_file "$agent")"
  echo "agent '$agent' stopped"
}

cmd_status() {
  local filter="${1:-}"
  shopt -s nullglob
  for dir in "$AGENTS_DIR"/*/; do
    local name; name="$(basename "$dir")"
    [ -z "$filter" ] || [ "$filter" = "$name" ] || continue
    if [ -f "$dir/pid" ] && kill -0 "$(cat "$dir/pid")" 2>/dev/null; then
      echo "$name running pid=$(cat "$dir/pid") vnc=127.0.0.1:$(cat "$dir/vnc-port" 2>/dev/null) log=$(serial_file "$name")"
    else
      echo "$name stopped"
    fi
  done
}

port_of() {
  local agent="${1:?agent name}"
  [ -f "$(port_file "$agent")" ] || die "agent '$agent' is not running"
  cat "$(port_file "$agent")"
}

cmd_shot() {
  local agent="${1:?agent name}" out="${2:-$ROOT/build/agents/$agent/screen.png}"
  local port; port="$(port_of "$agent")"
  curl -s -o "$out" "http://127.0.0.1:8787/screen.png" 2>/dev/null || true
  # Use the monitor for this agent's own framebuffer.
  local dir; dir="$(agent_dir "$agent")"
  rm -f "$dir/shot.ppm"
  python3 - "$(monitor_file "$agent")" "$dir/shot.ppm" <<'PY'
import socket, sys, time
sock_path, out = sys.argv[1], sys.argv[2]
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(sock_path)
time.sleep(0.2)
s.sendall(b"screendump %s\n" % out.encode())
time.sleep(0.8)
s.close()
PY
  if [ -f "$dir/shot.ppm" ]; then
    if command -v convert >/dev/null 2>&1; then
      convert "$dir/shot.ppm" "$out"
    else
      cp "$dir/shot.ppm" "${out%.png}.ppm"
      out="${out%.png}.ppm"
    fi
    echo "$out"
  else
    echo "warning: monitor screendump failed" >&2
  fi
}

cmd_key() {
  local agent="${1:?agent name}" key="${2:?key}"
  local port; port="$(port_of "$agent")"
  python3 "$ROOT/scripts/vnc-special-keys.py" "$port" "$key"
}

cmd_type() {
  local agent="${1:?agent name}" text="${2:?text}"
  local port; port="$(port_of "$agent")"
  python3 "$ROOT/scripts/vnc-type.py" "$port" "$text"
}

cmd_click() {
  local agent="${1:?agent name}" x="${2:?x}" y="${3:?y}"
  local port; port="$(port_of "$agent")"
  python3 "$ROOT/scripts/vnc-mouse.py" "$port" "$x" "$y" 1 "$x" "$y" 0
}

cmd_shell() {
  local agent="${1:?agent name}" port; port="$(port_of "$agent")"
  echo "export RKOS_AGENT=$agent"
  echo "export RKOS_VNC_PORT=$port"
  echo "export RKOS_SERIAL=$(serial_file "$agent")"
  echo "export RKOS_MONITOR=$(monitor_file "$agent")"
}

case "${1:-}" in
  start) shift; cmd_start "$@" ;;
  stop) shift; cmd_stop "$@" ;;
  status) shift; cmd_status "${1:-}" ;;
  shot) shift; cmd_shot "$@" ;;
  key) shift; cmd_key "$@" ;;
  type) shift; cmd_type "$@" ;;
  click) shift; cmd_click "$@" ;;
  shell) shift; cmd_shell "$@" ;;
  *) sed -n '2,12p' "$0"; exit 1 ;;
esac
