#!/usr/bin/env bash
# Boot the OS in QEMU (EDK2 AArch64 UEFI).
# usage: scripts/run-qemu.sh [esp.img] [--debug] [--live] [-- extra qemu args...]
#   --live : headless with VNC display :99 and HMP monitor socket build/monitor.sock,
#            so dashboard/grab.py can publish screenshots to the web dashboard.
set -euo pipefail
cd "$(dirname "$0")/.."
IMG="build/esp.img"; DEBUG=0; LIVE=0; EXTRA=()
while [ $# -gt 0 ]; do
  case "$1" in
    --debug) DEBUG=1; shift ;;
    --live) LIVE=1; shift ;;
    --) shift; EXTRA=("$@"); break ;;
    *) IMG="$1"; shift ;;
  esac
done
[ -f "$IMG" ] || { echo "missing $IMG (run scripts/build-esp.sh first)" >&2; exit 1; }
[ -f tools/firmware/AAVMF_CODE.fd ] || { echo "missing tools/firmware (run scripts/setup-qemu.sh)" >&2; exit 1; }
mkdir -p build
cp tools/firmware/AAVMF_VARS.fd build/vars.fd
DBG=()
[ "$DEBUG" = 1 ] && DBG=(-d guest_errors -D build/qemu.log)
DISPLAY_ARGS=(-nographic)
if [ "$LIVE" = 1 ]; then
  rm -f build/monitor.sock
  DISPLAY_ARGS=(-display vnc=:99 -monitor unix:build/monitor.sock,server,nowait)
fi
exec tools/qemu \
  -M virt -cpu cortex-a57 -smp 2 -m "${RKOS_RAM:-4096}" \
  "${DISPLAY_ARGS[@]}" \
  -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
  -drive if=pflash,format=raw,unit=1,file=build/vars.fd \
  -drive format=raw,file="$IMG",if=none,id=esp,readonly=on \
  -device virtio-blk-device,drive=esp \
  "${DBG[@]}" "${EXTRA[@]}"
