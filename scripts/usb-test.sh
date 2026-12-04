#!/usr/bin/env bash
# Stage 1: PCIe ECAM enumeration + xHCI detection on QEMU virt.
#
# Boots the kernel with `--features usb-selftest` and a qemu-xhci controller
# with a boot keyboard and a tablet attached, then checks:
#   * the xHCI PCI function was found (vendor 1b36:000d),
#   * its BAR0 is readable and the xHCI capability registers decode.
set -euo pipefail

# cargo lives in ~/.cargo/bin on the dev host.
export PATH="$HOME/.cargo/bin:$PATH"

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
OUT="$ROOT/build/usbtest"
TARGET="$OUT/target"
SERIAL="$OUT/serial.log"
KERNEL="$TARGET/aarch64-unknown-none/release/rkos-kernel"
mkdir -p "$OUT"

echo "== building kernel with --features usb-selftest =="
(
  cd "$ROOT/crates/kernel/kernel-boot"
  CARGO_TARGET_DIR="$TARGET" cargo build --release --features usb-selftest
)

rm -f "$SERIAL"
echo "== booting $KERNEL (qemu-xhci + usb-kbd + usb-tablet) =="
"$ROOT/tools/qemu" -M virt -cpu cortex-a57 -m 1024 -display none -no-reboot \
  -device qemu-xhci,id=xhci -device usb-kbd -device usb-tablet \
  -serial "file:$SERIAL" -monitor none \
  -kernel "$KERNEL" >"$OUT/qemu.log" 2>&1 &
QPID=$!
cleanup() {
  kill "$QPID" 2>/dev/null || true
  wait "$QPID" 2>/dev/null || true
}
trap cleanup EXIT

FOUND=0
for _ in $(seq 1 400); do
  if grep -qF "usb: xhci hciversion=" "$SERIAL" 2>/dev/null; then
    FOUND=1
    break
  fi
  if ! kill -0 "$QPID" 2>/dev/null; then
    break
  fi
  sleep 0.2
done
sleep 0.3
cleanup
trap - EXIT

echo "----- PCIe/xHCI serial lines -----"
tr -d '\r' < "$SERIAL" | grep -aE "pci:|usb:|clock:" | head -20
echo "-----------------------------------"

if ! tr -d '\r' < "$SERIAL" | grep -qE "pci: (qemu-xhci|nec-xhci|xhci) [0-9a-f]{2}:[0-9a-f]{2}\.[0-7] bar0=0x[0-9a-f]+ irq="; then
  echo "FAIL: PCIe xHCI line missing" >&2
  exit 1
fi
if ! tr -d '\r' < "$SERIAL" | grep -qE "usb: xhci hciversion=0x[0-9a-f]+ caplen=[0-9]+ ports=[1-9][0-9]*"; then
  echo "FAIL: xHCI capability line missing/ports=0" >&2
  exit 1
fi

echo "PASS: PCIe enumeration found xHCI and its capability registers"
echo "      serial: $SERIAL"
