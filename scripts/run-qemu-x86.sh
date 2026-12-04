#!/usr/bin/env bash
# Boot the rkos x86_64 M1 image in QEMU (q35 + OVMF + USB stick).
#
# usage: scripts/run-qemu-x86.sh [--img FILE] [--display none|gtk|sdl]
#                                [--serial FILE] [--monitor SOCK] [--ram MiB]
#                                [-- extra qemu args...]
#
# Defaults match the acceptance test: headless, serial to build/x86-serial.log,
# HMP monitor on build/x86-monitor.sock (use scripts/x86-screendump.py).
set -euo pipefail
cd "$(dirname "$0")/.."

IMG=dist/rkos-x86_64.img
DISPLAY_MODE="${RKOS_X86_DISPLAY:-none}"
SERIAL_LOG=build/x86-serial.log
MONITOR=build/x86-monitor.sock
RAM="${RKOS_X86_RAM:-1024}"
EXTRA=()
while [ $# -gt 0 ]; do
    case "$1" in
        --img) IMG="$2"; shift 2 ;;
        --display) DISPLAY_MODE="$2"; shift 2 ;;
        --serial) SERIAL_LOG="$2"; shift 2 ;;
        --monitor) MONITOR="$2"; shift 2 ;;
        --ram) RAM="$2"; shift 2 ;;
        --) shift; EXTRA=("$@"); break ;;
        -h|--help) sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "run-qemu-x86: unknown argument: $1" >&2; exit 2 ;;
    esac
done

[ -f "$IMG" ] || { echo "run-qemu-x86: missing $IMG (run scripts/build-x86.sh)" >&2; exit 1; }
[ -x tools/x86/qemu ] || { echo "run-qemu-x86: missing tools/x86/qemu (run scripts/setup-qemu-x86.sh)" >&2; exit 1; }
[ -f tools/x86/firmware/OVMF_CODE.fd ] || { echo "run-qemu-x86: missing OVMF firmware" >&2; exit 1; }

mkdir -p build/x86 "$(dirname "$SERIAL_LOG")" "$(dirname "$MONITOR")"
rm -f "$MONITOR"
# OVMF writes its variable store; use a fresh copy per run so the test does not
# depend on state from an earlier boot.
cp tools/x86/firmware/OVMF_VARS.fd build/x86/vars.fd
: >"$SERIAL_LOG"

exec tools/x86/qemu \
    -M q35 -cpu max -smp 2 -m "$RAM" \
    -vga std \
    -display "$DISPLAY_MODE" \
    -serial "file:$SERIAL_LOG" \
    -monitor "unix:$MONITOR,server,nowait" \
    -drive if=pflash,format=raw,unit=0,file=tools/x86/firmware/OVMF_CODE.fd,readonly=on \
    -drive if=pflash,format=raw,unit=1,file=build/x86/vars.fd \
    -drive if=none,id=esp,format=raw,file="$IMG",readonly=on \
    -device qemu-xhci,id=xhci \
    -device usb-storage,bus=xhci.0,drive=esp,removable=on \
    -no-reboot -nic none \
    "${EXTRA[@]}"
