#!/usr/bin/env bash
# End-to-end test for the UEFI GOP framebuffer fallback (UTM/real hardware).
#
# Boots the kernel through EDK2 **without** QEMU `ramfb`, with a GOP-producing
# display device and **without** a virtio keyboard. The kernel must:
#   * find `BootInfo.framebuffer`,
#   * log `gfx: GOP-Framebuffer ...`,
#   * start the desktop (it polls UART for keys when no keyboard exists),
#   * show the desktop/terminal in a HMP screendump,
#   * accept `version` typed over `-serial stdio` and print
#     `rkos 0.2.0 (kernel)` in the terminal window (verified by font matching).
#
# The repository's bundled QEMU/EDK2 build has no VirtioGpuDxe, so the default
# `virtio` mode needs a GOP-capable firmware/QEMU (UTM or a distro QEMU with
# virtio-gpu modules). On such hosts use:
#   RKOS_QEMU=/path/to/qemu-system-aarch64 \
#   QEMU_MODULE_DIR=/path/to/qemu/modules \
#   LD_LIBRARY_PATH=/path/to/qemu/libs:$LD_LIBRARY_PATH scripts/gop-test.sh
#
# `--ramfb-fallback` exercises the same kernel GOP code on any QEMU: it builds a
# `gop-only` kernel (skips the ramfb driver), keeps EDK2's ramfb GOP (800x600,
# BGRX) and runs the identical desktop/UART/screenshot checks. Use this when
# the host cannot produce a GOP for virtio-gpu; UTM does not need it.
#
# usage: scripts/gop-test.sh [--timeout SEC] [--out DIR] [--qemu BIN]
#                            [--firmware CODE VARS] [--ramfb-fallback]
#                            [--no-build] [--bartest-only]
#
# Artifacts: build/gop-test/serial.log, qemu.log, screen.ppm, screen.png.
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

TIMEOUT=240
OUT=build/gop-test
QEMU=${RKOS_QEMU:-tools/qemu}
FW_CODE=tools/firmware/AAVMF_CODE.fd
FW_VARS=tools/firmware/AAVMF_VARS.fd
RAMFB_FALLBACK=0
DO_BUILD=1
BARTEST_ONLY=0
while [ $# -gt 0 ]; do
  case "$1" in
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --qemu) QEMU="$2"; shift 2 ;;
    --firmware) FW_CODE="$2"; FW_VARS="$3"; shift 3 ;;
    --ramfb-fallback) RAMFB_FALLBACK=1; shift ;;
    --no-build) DO_BUILD=0; shift ;;
    --bartest-only) BARTEST_ONLY=1; shift ;;
    -h|--help) sed -n '2,35p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "gop-test: unknown argument: $1" >&2; exit 2 ;;
  esac
done

OUT_ABS="$(pwd)/$OUT"
SERIAL="$OUT/serial.log"
QLOG="$OUT/qemu.log"
MON="$OUT_ABS/monitor.sock"
PPM="$OUT_ABS/screen.ppm"
PNG="$OUT_ABS/screen.png"
mkdir -p "$OUT"
rm -f "$SERIAL" "$QLOG" "$MON" "$PPM" "$PNG"

# --- BAR mapping self-test (no UEFI needed) ---------------------------------
run_bartest() {
  local target="$OUT_ABS/bartest-target"
  local log="$OUT/bartest.log"
  echo "== GOP BAR self-test =="
  if [ "$DO_BUILD" -eq 1 ]; then
    (cd crates/kernel/kernel-boot && \
      CARGO_TARGET_DIR="$target" cargo build --release --quiet --features gop-bartest) || {
      echo "FAIL: kernel build with gop-bartest" >&2
      return 1
    }
  fi
  local kernel="$target/aarch64-unknown-none/release/rkos-kernel"
  [ -f "$kernel" ] || { echo "FAIL: $kernel missing" >&2; return 1; }
  timeout 40 "$QEMU" -M virt -cpu cortex-a57 -smp 2 -m 1024 \
    -display none -serial stdio -monitor none -kernel "$kernel" >"$log" 2>&1
  if grep -q "gop-bartest: BAR map + BGRX + cache-skip OK" "$log" \
     && grep -q "GOP-Framebuffer 0x100000000 .* (BAR, gemappt)" "$log"; then
    echo "PASS: GOP BAR mapping + BGRX + cache skip (see $log)"
    return 0
  fi
  echo "FAIL: GOP BAR self-test (see $log)" >&2
  tr -d '\r' < "$log" | grep -E "gop-bartest|GOP-Framebuffer|EXCEPTION|panic" | tail -10 >&2
  return 1
}

if ! run_bartest; then
  [ "$BARTEST_ONLY" -eq 1 ] && exit 1
fi
[ "$BARTEST_ONLY" -eq 1 ] && exit 0

# --- build kernel/bootloader/ESP --------------------------------------------
EFI=crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi
KERNEL=crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel
if [ "$RAMFB_FALLBACK" -eq 1 ]; then
  # Skip the ramfb driver; EDK2's ramfb GOP is still the BootInfo surface.
  KERNEL="$OUT_ABS/target/aarch64-unknown-none/release/rkos-kernel"
fi
ESP="$OUT_ABS/esp.img"

if [ "$DO_BUILD" -eq 1 ]; then
  echo "== building bootloader + kernel =="
  (cd crates/bootloader && cargo build --release --quiet) || exit 1
  if [ "$RAMFB_FALLBACK" -eq 1 ]; then
    (cd crates/kernel/kernel-boot && \
      CARGO_TARGET_DIR="$OUT_ABS/target" cargo build --release --quiet --features gop-only) || exit 1
  else
    (cd crates/kernel/kernel-boot && cargo build --release --quiet) || exit 1
  fi
  echo "== building ESP =="
  scripts/build-esp.sh "$EFI" "$ESP" 64 "$KERNEL" none >/dev/null || exit 1
fi
[ -f "$KERNEL" ] || { echo "FAIL: kernel ELF missing: $KERNEL" >&2; exit 1; }

# --- QEMU -------------------------------------------------------------------
cp "$FW_VARS" "$OUT/vars.fd"
FIFO="$OUT/stdin.$$"
rm -f "$FIFO"
mkfifo "$FIFO"
exec 9<>"$FIFO"
cleanup() {
  exec 9>&- 2>/dev/null || true
  if [ -n "${QPID:-}" ]; then
    kill "$QPID" 2>/dev/null || true
    ps -o pid= --ppid "$QPID" 2>/dev/null | xargs -r kill 2>/dev/null || true
    wait "$QPID" 2>/dev/null || true
  fi
  rm -f "$FIFO" "$MON"
}
trap cleanup EXIT INT TERM

DISPLAY_ARGS=()
if [ "$RAMFB_FALLBACK" -eq 1 ]; then
  DISPLAY_ARGS=(-device ramfb)
  MODE=ramfb-fallback
else
  # UTM-like: GOP from virtio-gpu-pci, no ramfb, no keyboard.
  if ! "$QEMU" -M virt -display none -device virtio-gpu-pci,help >/dev/null 2>&1; then
    echo "FAIL: $QEMU has no virtio-gpu-pci device." >&2
    echo "      Use a GOP-capable QEMU (e.g. RKOS_QEMU=/path/to/qemu-system-aarch64" >&2
    echo "      with QEMU_MODULE_DIR/LD_LIBRARY_PATH set) or --ramfb-fallback." >&2
    exit 1
  fi
  DISPLAY_ARGS=(-device virtio-gpu-pci)
  MODE=virtio-gpu
fi
echo "booting GOP test kernel ($MODE, no ramfb keyboard, display none) ..."
timeout "$TIMEOUT" "$QEMU" -M virt -cpu cortex-a57 -smp 2 -m "${RKOS_RAM:-4096}" \
  -display none -serial stdio -monitor "unix:${MON},server,nowait" \
  -drive if=pflash,format=raw,unit=0,file="$FW_CODE",readonly=on \
  -drive if=pflash,format=raw,unit=1,file="$OUT/vars.fd" \
  -drive format=raw,file="$ESP",if=none,id=esp,readonly=on \
  -device virtio-blk-device,drive=esp \
  "${DISPLAY_ARGS[@]}" < "$FIFO" > "$SERIAL" 2>"$QLOG" &
QPID=$!

DEADLINE=$((SECONDS + TIMEOUT))
wait_for() {
  local pattern="$1"
  while [ "$SECONDS" -lt "$DEADLINE" ]; do
    if grep -qF -- "$pattern" "$SERIAL" 2>/dev/null; then
      return 0
    fi
    if ! kill -0 "$QPID" 2>/dev/null; then
      return 1
    fi
    sleep 0.2
  done
  return 1
}

STATUS=0
if ! wait_for "rkos kernel: boot OK"; then
  echo "FAIL: kernel boot banner missing" >&2
  STATUS=1
fi
if [ "$STATUS" -eq 0 ] && ! wait_for "gfx: GOP-Framebuffer"; then
  echo "FAIL: no 'gfx: GOP-Framebuffer' line" >&2
  echo "      (the firmware/QEMU did not expose a GOP for $MODE;" >&2
  echo "       use a GOP-capable firmware or --ramfb-fallback)" >&2
  STATUS=1
fi
if [ "$STATUS" -eq 0 ] && ! wait_for "desktop: terminal window open"; then
  echo "FAIL: desktop did not start" >&2
  STATUS=1
fi
if [ "$STATUS" -eq 0 ] && ! wait_for "desktop: no virtio-keyboard, UART input only"; then
  echo "FAIL: desktop did not report UART-only input" >&2
  STATUS=1
fi

# --- screenshot helper -------------------------------------------------------
shot() {
  python3 - "$MON" "$1" <<'PY'
import socket, sys, time
sock, path = sys.argv[1], sys.argv[2]
for _ in range(80):
    try:
        s = socket.socket(socket.AF_UNIX)
        s.settimeout(3.0)
        s.connect(sock)
        break
    except OSError:
        time.sleep(0.1)
else:
    print("screendump: monitor socket not reachable", file=sys.stderr)
    sys.exit(1)
try:
    s.sendall(f"screendump {path}\n".encode())
    time.sleep(0.6)
    try:
        s.recv(4096)
    except OSError:
        pass
finally:
    s.close()
for _ in range(50):
    import pathlib
    if pathlib.Path(path).exists() and pathlib.Path(path).stat().st_size > 64:
        sys.exit(0)
    time.sleep(0.1)
print("screendump: file did not appear", file=sys.stderr)
sys.exit(1)
PY
}

if [ "$STATUS" -eq 0 ]; then
  # The desktop polls UART; wait for the first frame, then type `version`.
  sleep 1
  printf 'version\r' >&9
  FOUND=0
  for _ in $(seq 1 12); do
    sleep 0.7
    if shot "$PPM" && python3 scripts/screenshot-text.py "$PPM" "rkos 0.2.0 (kernel)" >/dev/null 2>&1; then
      FOUND=1
      break
    fi
  done
  if [ "$FOUND" -ne 1 ]; then
    echo "FAIL: screenshot does not contain 'rkos 0.2.0 (kernel)'" >&2
    STATUS=1
  else
    echo "PASS: screenshot contains 'rkos 0.2.0 (kernel)'"
  fi
  if [ -f "$PPM" ]; then
    if command -v convert >/dev/null 2>&1; then
      convert "$PPM" "$PNG" 2>/dev/null || cp "$PPM" "$PNG"
    else
      cp "$PPM" "$PNG"
    fi
  fi
fi

echo "----- serial log (GOP/desktop lines) -----"
tr -d '\r' < "$SERIAL" | grep -aE "gfx: GOP|desktop:|bootsplash: desktop|EXCEPTION|panic" | tail -20 || true
echo "----- artifacts -----"
ls -l "$PPM" "$PNG" 2>/dev/null || true

if [ "$STATUS" -ne 0 ]; then
  echo "FAIL: GOP framebuffer test ($MODE)" >&2
  exit 1
fi
echo "PASS: GOP framebuffer desktop + UART input ($MODE)"
echo "      serial: $SERIAL"
echo "      screenshot: $PNG"
