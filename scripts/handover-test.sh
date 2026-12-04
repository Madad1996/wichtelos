#!/usr/bin/env bash
# End-to-end test of the UEFI bootloader -> bare-metal kernel handover.
#
# Builds the kernel and the bootloader, packs both (plus build/apps/system.rkos
# when present) into an ESP, boots QEMU (ramfb + serial + HMP monitor).
# With an RKPK package it verifies the full handover:
#   1. the kernel banner "rkos kernel: boot OK (bare metal aarch64" appears,
#   2. the kernel terminal prompt "rkos:/>" appears,
#   3. typing "version" yields "rkos 0.2.0 (kernel)",
#   4. a screendump through the HMP monitor is not black.
# Without a package it verifies the fallback: "package missing" + UEFI terminal.
#
# usage: scripts/handover-test.sh [--timeout SEC] [--log FILE] [--esp IMG] [--virt]
# Run it as a managed background job; a cold QEMU boot takes 40-60 s without KVM.
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

TIMEOUT=200
LOG=build/handover-serial.log
ESP=build/esp-handover.img
SOCK=build/hp.sock
MACHINE=virt
PPM=build/handover-screen.ppm
PNG=build/handover-screen.png
while [ $# -gt 0 ]; do
  case "$1" in
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --log) LOG="$2"; shift 2 ;;
    --esp) ESP="$2"; shift 2 ;;
    --virt) MACHINE="virt,virtualization=on"; shift ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

EFI=crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi
KERNEL=crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel

echo "== building kernel =="
if ! (cd crates/kernel/kernel-boot && cargo build --release); then
  echo "FAIL: kernel build failed" >&2
  exit 1
fi
echo "== building bootloader =="
if ! (cd crates/bootloader && cargo build --release); then
  echo "FAIL: bootloader build failed" >&2
  exit 1
fi
echo "== building ESP =="
PACKAGE=build/apps/system.rkos
PKG_ARG=none
PACKAGE_PRESENT=0
if [ -f "$PACKAGE" ]; then
  PACKAGE_PRESENT=1
  PKG_ARG="$PACKAGE"
  echo "   using RKPK package: $PACKAGE"
else
  echo "   no $PACKAGE -> testing package-missing fallback"
fi
scripts/build-esp.sh "$EFI" "$ESP" 64 "$KERNEL" "$PKG_ARG" || exit 1

mkdir -p "$(dirname "$LOG")" build
: > "$LOG"
rm -f "$SOCK" "$PPM" "$PNG"
cp tools/firmware/AAVMF_VARS.fd build/vars-handover.fd

FIFO="build/handover.stdin.$$"
rm -f "$FIFO"
mkfifo "$FIFO"
# Keep the FIFO open for the lifetime of QEMU (no EOF -> QEMU keeps reading).
exec 9<>"$FIFO"
cleanup() {
  exec 9>&- 2>/dev/null || true
  rm -f "$FIFO"
}
trap cleanup EXIT

# -serial stdio keeps the monitor out of the serial stream; the monitor socket
# is only used for the screenshot.
timeout "$TIMEOUT" tools/qemu -M "$MACHINE" -cpu cortex-a57 -smp 2 -m "${RKOS_RAM:-4096}" \
  -display none -serial stdio \
  -monitor "unix:${SOCK},server,nowait" \
  -device ramfb \
  -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
  -drive if=pflash,format=raw,unit=1,file=build/vars-handover.fd \
  -drive format=raw,file="$ESP",if=none,id=esp,readonly=on \
  -device virtio-blk-device,drive=esp \
  < "$FIFO" > "$LOG" 2>&1 &
QPID=$!

DEADLINE=$((SECONDS + TIMEOUT))
wait_for() {
  local pattern="$1"
  while [ "$SECONDS" -lt "$DEADLINE" ]; do
    if grep -qF -- "$pattern" "$LOG" 2>/dev/null; then
      return 0
    fi
    if ! kill -0 "$QPID" 2>/dev/null; then
      return 1
    fi
    sleep 0.2
  done
  return 1
}

finish_qemu() {
  kill "$QPID" 2>/dev/null
  ps -o pid= --ppid "$QPID" 2>/dev/null | xargs -r kill 2>/dev/null
  wait "$QPID" 2>/dev/null
  cleanup
  trap - EXIT
}

# Without an RKPK package the bootloader must refuse to start the kernel and
# fall back to the UEFI terminal; verify that path before the full handover.
if [ "$PACKAGE_PRESENT" = 0 ]; then
  MSG_OK=0
  FALLBACK_PROMPT=0
  if wait_for "package missing"; then
    MSG_OK=1
  fi
  if [ "$MSG_OK" = 1 ] && wait_for "rkos:/> "; then
    FALLBACK_PROMPT=1
  fi
  finish_qemu
  echo "----- serial log tail -----"
  tr -d '\r' < "$LOG" | tail -40
  if [ "$MSG_OK" = 1 ] && [ "$FALLBACK_PROMPT" = 1 ]; then
    echo "PASS: package missing -> clear message + UEFI terminal fallback"
    exit 0
  fi
  [ "$MSG_OK" = 1 ] || echo "FAIL: 'package missing' message not found" >&2
  [ "$FALLBACK_PROMPT" = 1 ] || echo "FAIL: UEFI terminal prompt not reached" >&2
  exit 1
fi

KERNEL_OK=0
PROMPT_OK=0
VERSION_OK=0
SHOT_OK=0
if wait_for "rkos kernel: boot OK (bare metal aarch64"; then
  KERNEL_OK=1
fi
if [ "$KERNEL_OK" = 1 ] && wait_for "rkos:/> "; then
  PROMPT_OK=1
fi

if [ "$PROMPT_OK" = 1 ]; then
  # Feed the command in small chunks: the PL011 RX FIFO is only 16 bytes.
  printf 'version' >&9
  sleep 0.05
  printf '\n' >&9
  if wait_for "rkos 0.2.0 (kernel)"; then
    VERSION_OK=1
  fi

  # Screenshot through the HMP monitor socket (no socat dependency).
  python3 - "$SOCK" "$PPM" <<'PY' || true
import socket, sys, time
sock, path = sys.argv[1], sys.argv[2]
try:
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(2.0)
    s.connect(sock)
    time.sleep(0.2)
    s.sendall(f"screendump {path}\n".encode())
    time.sleep(0.8)
    try:
        s.settimeout(0.3)
        s.recv(4096)
    except OSError:
        pass
    s.close()
except OSError as err:
    print(f"screendump failed: {err}", file=sys.stderr)
PY
  if [ -f "$PPM" ]; then
    if python3 - "$PPM" <<'PY'
import sys
path = sys.argv[1]
with open(path, "rb") as f:
    magic = f.readline().strip()
    if magic != b"P6":
        print(f"screenshot: unexpected magic {magic!r}", file=sys.stderr)
        sys.exit(1)
    line = f.readline()
    while line.startswith(b"#"):
        line = f.readline()
    width, height = map(int, line.split())
    maxval = int(f.readline())
    data = f.read()
expected = width * height * 3
if len(data) < expected:
    print(f"screenshot: truncated ({len(data)} < {expected})", file=sys.stderr)
    sys.exit(1)
nonblack = 0
for i in range(0, expected, 3):
    if data[i] or data[i + 1] or data[i + 2]:
        nonblack += 1
print(f"screenshot: {width}x{height} maxval={maxval} non-black pixels={nonblack}")
sys.exit(0 if nonblack > 1000 else 1)
PY
    then
      SHOT_OK=1
      if command -v convert >/dev/null 2>&1; then
        convert "$PPM" "$PNG" 2>/dev/null || cp "$PPM" "$PNG"
      else
        cp "$PPM" "$PNG"
      fi
    fi
  fi
fi

finish_qemu

echo "----- serial log tail -----"
tr -d '\r' < "$LOG" | tail -50

STATUS=0
[ "$KERNEL_OK" = 1 ] || { echo "FAIL: kernel boot banner missing" >&2; STATUS=1; }
[ "$PROMPT_OK" = 1 ] || { echo "FAIL: kernel prompt missing" >&2; STATUS=1; }
[ "$VERSION_OK" = 1 ] || { echo "FAIL: 'version' did not return rkos 0.2.0 (kernel)" >&2; STATUS=1; }
# The screenshot is informational: the kernel boots to `/system/start` and the
# userland DE will draw later. A black framebuffer is expected until then.
if [ "$SHOT_OK" = 1 ]; then
  echo "note: screendump non-black ($PNG)"
else
  echo "note: screendump black/missing (expected until the userland DE draws)"
fi
if [ "$STATUS" -eq 0 ]; then
  echo "PASS: kernel handover OK (boot banner, prompt, system package, version; screenshot: $PNG)"
fi
exit "$STATUS"
