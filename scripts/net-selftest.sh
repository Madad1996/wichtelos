#!/usr/bin/env bash
# End-to-end test for the virtio-net driver (DeviceID 1, virtio-mmio).
#
# Boots the kernel with `--features net-selftest`, a virtio-net device backed by
# QEMU's user-mode network (`-netdev user`, 10.0.2.0/24, gateway 10.0.2.2) and
# verifies:
#
#   1. the transport found the device and negotiated MAC/status features
#      (`virtio-net: legacy v1 ... hdr 10 B, queues RX/TX ...`),
#   2. the MAC address read from config space is QEMU's default
#      `52:54:00:12:34:56`,
#   3. the driver built and sent a broadcast ARP request for 10.0.2.2,
#   4. QEMU's user-net answered and the RX path delivered the reply:
#      `virtio-net: mac 52:54:00:12:34:56, ARP reply von 10.0.2.2`.
#
# usage: scripts/net-selftest.sh [--timeout SEC] [--kernel ELF] [--out DIR]
#                                [--no-build] [--modern]
#
#   --modern  add `-global virtio-mmio.force-legacy=false` (transport v2,
#             12-byte virtio_net_hdr instead of 10).
#
# The kernel is built with `--features net-selftest` into a private target
# directory (`$OUT/target`), so the default desktop/ESP build is untouched.
# Run this script as a managed background job: a cold QEMU boot takes 30-60 s
# without KVM.
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

KERNEL=""
OUT="build/nettest"
TIMEOUT=200
DO_BUILD=1
MODERN=0

while [ $# -gt 0 ]; do
  case "$1" in
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --kernel) KERNEL="$2"; DO_BUILD=0; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --no-build) DO_BUILD=0; shift ;;
    --modern) MODERN=1; shift ;;
    -h|--help)
      sed -n '2,28p' "$0" | sed 's/^# \{0,1\}//'
      exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

mkdir -p "$OUT"
OUT_ABS="$(cd "$OUT" && pwd)"
SERIAL="$OUT_ABS/serial.log"
MON="$OUT_ABS/monitor.sock"
QLOG="$OUT_ABS/qemu.log"

if [ "$DO_BUILD" -eq 1 ]; then
  echo "building kernel with --features net-selftest ..."
  TARGET_DIR="$OUT_ABS/target"
  if ! (cd crates/kernel/kernel-boot && CARGO_TARGET_DIR="$TARGET_DIR" cargo build --release --features net-selftest); then
    echo "FAIL: kernel build failed" >&2
    exit 1
  fi
  KERNEL="$TARGET_DIR/aarch64-unknown-none/release/rkos-kernel"
fi
if [ ! -f "$KERNEL" ]; then
  echo "FAIL: kernel ELF missing: $KERNEL" >&2
  exit 1
fi

rm -f "$SERIAL" "$MON" "$QLOG"
echo "booting $KERNEL (virtio-net, QEMU user-net 10.0.2.0/24) ..."
QEMU_ARGS=(
  -M virt -cpu cortex-a57 -m 1024
  -display none
  -no-reboot
  -device virtio-net-device,netdev=n0
  -netdev user,id=n0
  -serial "file:$SERIAL"
  -monitor "unix:$MON,server,nowait"
  -kernel "$KERNEL"
)
if [ "$MODERN" -eq 1 ]; then
  QEMU_ARGS=(-global virtio-mmio.force-legacy=false "${QEMU_ARGS[@]}")
fi
tools/qemu "${QEMU_ARGS[@]}" >"$QLOG" 2>&1 &
QPID=$!

cleanup() {
  if kill -0 "$QPID" 2>/dev/null; then
    kill "$QPID" 2>/dev/null || true
  fi
  wait "$QPID" 2>/dev/null || true
  rm -f "$MON"
}
trap cleanup EXIT INT TERM

wait_for() {
  local pattern="$1"
  local limit="$2"
  local waited=0
  while [ "$waited" -lt "$limit" ]; do
    if grep -aqF -- "$pattern" "$SERIAL" 2>/dev/null; then
      return 0
    fi
    if ! kill -0 "$QPID" 2>/dev/null; then
      return 1
    fi
    sleep 0.2
    waited=$((waited + 1))
  done
  return 1
}

FAIL=0
check_log() {
  local pattern="$1"
  local label="$2"
  if grep -aqF -- "$pattern" "$SERIAL" 2>/dev/null; then
    echo "PASS: $label"
  else
    echo "FAIL: $label (missing '$pattern')" >&2
    FAIL=1
  fi
}

if ! wait_for "rkos kernel: boot OK" $((TIMEOUT * 5)); then
  echo "FAIL: kernel boot banner missing within ${TIMEOUT}s" >&2
  tail -20 "$QLOG" >&2 || true
  tr -d '\r' < "$SERIAL" | tail -30 >&2 || true
  exit 1
fi
if ! wait_for "ARP reply von 10.0.2.2" $((TIMEOUT * 5)); then
  echo "FAIL: no ARP reply from 10.0.2.2 within ${TIMEOUT}s" >&2
  tr -d '\r' < "$SERIAL" | tail -40 >&2 || true
  exit 1
fi

check_log "virtio: mmio[" "virtio-mmio transport"
check_log "id=1 version=" "virtio-net found (DeviceID 1)"
check_log "virtio-net: mac 52:54:00:12:34:56, ARP reply von 10.0.2.2" "MAC + ARP reply von 10.0.2.2"

if [ "$MODERN" -eq 1 ]; then
  check_log "virtio-net: modern v2" "modern transport init"
  check_log "hdr 12 B" "modern 12-byte virtio_net_hdr"
else
  check_log "virtio-net: legacy v1" "legacy transport init"
  check_log "hdr 10 B" "legacy 10-byte virtio_net_hdr"
fi

if grep -aqE "PANIC|panic|Exception|exception" "$SERIAL" 2>/dev/null; then
  echo "FAIL: panic/exception in the serial log" >&2
  FAIL=1
fi

echo "--- serial log (virtio-net lines) ---"
tr -d '\r\000' < "$SERIAL" | grep -aE "virtio: mmio|virtio-net" | tail -20 || true

if [ "$FAIL" -ne 0 ]; then
  echo "FAIL: virtio-net self-test failed" >&2
  echo "serial log: $SERIAL" >&2
  exit 1
fi
echo "PASS: virtio-net self-test (MAC + ARP reply von 10.0.2.2)"
echo "serial log: $SERIAL"
