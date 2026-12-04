#!/usr/bin/env bash
# End-to-end M1 acceptance test for x86_64.
#
#  1. build the loader/kernel and dist/rkos-x86_64.img (unless --no-build),
#  2. boot the image from an emulated USB stick in q35 + OVMF,
#  3. wait until the kernel reports "M1 screen drawn" on COM1,
#  4. grab a QEMU screendump and verify it is a non-blank image,
#  5. require the expected serial markers.
#
# usage: scripts/test-x86.sh [--no-build] [--timeout SEC] [--keep]
#
# Artifacts:
#   build/x86/serial.log        full COM1 log
#   build/x86/screen.ppm        raw QEMU screendump
#   .live/x86-screen.png        converted screenshot
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

BUILD=1
TIMEOUT=120
KEEP=0
while [ $# -gt 0 ]; do
    case "$1" in
        --no-build) BUILD=0; shift ;;
        --timeout) TIMEOUT="$2"; shift 2 ;;
        --keep) KEEP=1; shift ;;
        -h|--help) sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "test-x86: unknown argument: $1" >&2; exit 2 ;;
    esac
done

LOG=build/x86/serial.log
SOCK=build/x86/monitor.sock
PPM=build/x86/screen.ppm
PNG=.live/x86-screen.png
mkdir -p build/x86 .live
# Clear stale artifacts *before* launching QEMU: a previous run's serial log
# would otherwise satisfy the marker checks while the new QEMU is still in
# firmware and the screenshot would capture the boot logo instead of rkos.
rm -f "$SOCK" "$PPM" "$PNG"
: > "$LOG"

if [ "$BUILD" = 1 ]; then
    scripts/build-x86.sh
fi

QEMU_PID=""
cleanup() {
    if [ -n "$QEMU_PID" ] && kill -0 "$QEMU_PID" 2>/dev/null; then
        kill "$QEMU_PID" 2>/dev/null || true
        wait "$QEMU_PID" 2>/dev/null || true
    fi
    rm -f "$SOCK"
}
trap cleanup EXIT

scripts/run-qemu-x86.sh --serial "$PWD/$LOG" --monitor "$PWD/$SOCK" &
QEMU_PID=$!

# Wait until QEMU created the HMP socket, so a screendump cannot race the
# monitor setup.
for _ in $(seq 1 100); do
    [ -S "$SOCK" ] && break
    if ! kill -0 "$QEMU_PID" 2>/dev/null; then
        echo "test-x86: QEMU exited during startup" >&2
        exit 1
    fi
    sleep 0.1
done
[ -S "$SOCK" ] || { echo "test-x86: monitor socket was not created" >&2; exit 1; }

wait_for_log() {
    local pattern="$1" deadline=$((SECONDS + TIMEOUT))
    while [ "$SECONDS" -lt "$deadline" ]; do
        if grep -qF -- "$pattern" "$LOG" 2>/dev/null; then
            return 0
        fi
        if ! kill -0 "$QEMU_PID" 2>/dev/null; then
            echo "test-x86: QEMU exited before '$pattern'" >&2
            return 1
        fi
        sleep 0.25
    done
    echo "test-x86: timeout waiting for '$pattern'" >&2
    return 1
}

fail() {
    echo "FAIL: $*" >&2
    echo "----- serial log tail -----" >&2
    tr -d '\r' < "$LOG" 2>/dev/null | tail -40 >&2 || true
    exit 1
}

echo "[1/4] waiting for kernel serial marker"
wait_for_log "ExitBootServices ok" || fail "ExitBootServices did not succeed"
wait_for_log "long mode + own page tables active" || fail "kernel did not activate page tables"
wait_for_log "M1 screen drawn" || fail "kernel did not draw the M1 screen"

echo "[2/4] capturing framebuffer screenshot"
for _ in $(seq 1 20); do
    if python3 scripts/x86-screendump.py "$SOCK" "$PWD/$PPM"; then
        break
    fi
    sleep 0.5
done
[ -s "$PPM" ] || fail "QEMU screendump failed"

if command -v magick >/dev/null 2>&1; then
    magick "$PPM" "$PNG"
else
    convert "$PPM" "$PNG" 2>/dev/null
fi
[ -s "$PNG" ] || fail "screenshot conversion failed"
python3 scripts/x86-check-screen.py "$PPM" || fail "framebuffer screenshot looks blank"

echo "[3/4] checking required serial markers"
for marker in \
    "rkos 0.2.0 (x86_64)" \
    "BootInfo ok" \
    "GDT + TSS loaded" \
    "IDT loaded" \
    "identity 0..4 GiB" \
    "PANEL_ROTATION=90 deg"; do
    grep -qF -- "$marker" "$LOG" || fail "missing serial marker: $marker"
done

echo "[4/4] artifacts"
echo "serial: $LOG"
echo "screen: $PPM"
echo "png:    $PNG ($(stat -c%s "$PNG") bytes)"
echo "image:  dist/rkos-x86_64.img sha256=$(sha256sum dist/rkos-x86_64.img | cut -d' ' -f1)"
echo
echo "----- serial log (kernel part) -----"
tr -d '\r' < "$LOG" | sed -n '/rkos 0.2.0 (x86_64)/,$p' | head -40
echo
echo "PASS: x86_64 M1 boots to a GOP screen"
if [ "$KEEP" = 1 ]; then
    echo "test-x86: --keep set; QEMU stays alive until Ctrl-C"
    wait "$QEMU_PID"
fi
