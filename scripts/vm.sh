#!/usr/bin/env bash
# Run the OS in a QEMU instance that serves VNC over WebSocket for the browser
# (noVNC), in addition to the HMP monitor used for screenshots.
# usage: scripts/vm.sh [esp.img] [--kernel kernel.elf] [--stop]
set -uo pipefail
cd "$(dirname "$0")/.."
IMG="build/esp.img"; KERNEL=""; STOP=0
while [ $# -gt 0 ]; do
  case "$1" in
    --kernel) KERNEL="$2"; shift 2 ;;
    --stop) STOP=1; shift ;;
    *) IMG="$1"; shift ;;
  esac
done
PIDFILE=.live/run/vm.pid
if [ "$STOP" = 1 ]; then
  [ -f "$PIDFILE" ] && kill "$(cat "$PIDFILE")" 2>/dev/null
  rm -f "$PIDFILE"; echo "vm stopped"; exit 0
fi
mkdir -p .live/run build
[ -f "$IMG" ] || { echo "missing $IMG" >&2; exit 1; }
cp tools/firmware/AAVMF_VARS.fd build/vars-vm.fd
rm -f build/monitor.sock
if [ -n "$KERNEL" ]; then
  # Fast bring-up: boot the bare-metal kernel ELF directly, still with VNC.
  exec tools/qemu -M virt -cpu cortex-a57 -smp 2 -m "${RKOS_RAM:-4096}" \
    -display vnc=0.0.0.0:1,websocket=on \
    -monitor unix:build/monitor.sock,server,nowait \
    -serial file:.live/serial.log \
    -kernel "$KERNEL"
else
  exec tools/qemu -M virt -cpu cortex-a57 -smp 2 -m "${RKOS_RAM:-4096}" \
    -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
    -drive if=pflash,format=raw,unit=1,file=build/vars-vm.fd \
    -drive format=raw,file="$IMG",if=none,id=esp \
    -device virtio-blk-device,drive=esp \
    -display vnc=0.0.0.0:1,websocket=on \
    -monitor unix:build/monitor.sock,server,nowait \
    -serial file:.live/serial.log
fi
