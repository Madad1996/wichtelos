#!/usr/bin/env bash
# End-to-end test for the virtio-blk driver.
#
# Creates a 32 MiB FAT32 image, boots the kernel with
# `-drive ...,if=none,id=disk -device virtio-blk-device,drive=disk` and checks:
#
#   1. `virtio-blk: 65536 Sektoren (32 MiB), lese/schreibe OK` (device found,
#      capacity read, read/write/flush round-trip),
#   2. sector 0 carries the FAT32 boot signature (0x55AA at 510/511 and
#      "FAT32" at BPB offset 82),
#   3. the sector-100 write/read round-trip is visible in the **host image**
#      after QEMU exits (persistence proof),
#   4. the FAT boot sector was not touched by the scratch write,
#   5. no exception/panic in the serial log.
#
# usage: scripts/blk-test.sh [--timeout SEC] [--kernel ELF] [--out DIR]
#                            [--no-build] [--size-mb N]
#
# The kernel is built with `--features blk-selftest` into a private target
# directory (`$OUT/target`), so the default desktop/ESP build is untouched.
# Run this script as a managed background job: a cold QEMU boot takes 30-60 s
# without KVM.
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

KERNEL=""
OUT="build/blktest"
TIMEOUT=200
DO_BUILD=1
IMG_MB=32

while [ $# -gt 0 ]; do
  case "$1" in
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --kernel) KERNEL="$2"; DO_BUILD=0; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --no-build) DO_BUILD=0; shift ;;
    --size-mb) IMG_MB="$2"; shift 2 ;;
    -h|--help)
      sed -n '2,25p' "$0" | sed 's/^# \{0,1\}//'
      exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

mkdir -p "$OUT"
OUT_ABS="$(cd "$OUT" && pwd)"
SERIAL="$OUT_ABS/serial.log"
MON="$OUT_ABS/monitor.sock"
QLOG="$OUT_ABS/qemu.log"
IMG="$OUT_ABS/disk.img"
EXPECT_SECTORS=$((IMG_MB * 1024 * 1024 / 512))

if [ "$DO_BUILD" -eq 1 ]; then
  echo "building kernel with --features blk-selftest ..."
  TARGET_DIR="$OUT_ABS/target"
  if ! (cd crates/kernel/kernel-boot && CARGO_TARGET_DIR="$TARGET_DIR" cargo build --release --features blk-selftest); then
    echo "FAIL: kernel build failed" >&2
    exit 1
  fi
  KERNEL="$TARGET_DIR/aarch64-unknown-none/release/rkos-kernel"
fi
if [ ! -f "$KERNEL" ]; then
  echo "FAIL: kernel ELF missing: $KERNEL" >&2
  exit 1
fi

echo "creating a ${IMG_MB} MiB FAT32 image ..."
rm -f "$IMG"
if ! dd if=/dev/zero of="$IMG" bs=1M count="$IMG_MB" status=none; then
  echo "FAIL: dd failed" >&2
  exit 1
fi
if command -v mkfs.vfat >/dev/null 2>&1; then
  MKFS=mkfs.vfat
elif command -v mkfs.fat >/dev/null 2>&1; then
  MKFS=mkfs.fat
else
  echo "FAIL: neither mkfs.vfat nor mkfs.fat is installed" >&2
  exit 1
fi
if ! "$MKFS" -F 32 "$IMG" >/dev/null 2>&1; then
  echo "FAIL: $MKFS -F 32 failed" >&2
  exit 1
fi

# Host-side sanity: the image really is FAT32 before the kernel sees it.
if ! python3 - "$IMG" <<'PY'
import pathlib
import sys

data = pathlib.Path(sys.argv[1]).read_bytes()
boot = data[:512]
ok = boot[510] == 0x55 and boot[511] == 0xAA and boot[82:87] == b"FAT32"
print(
    f"host image before boot : 0x{boot[510]:02x}{boot[511]:02x} "
    f"{boot[82:87]!r} -> {'OK' if ok else 'FAIL'}"
)
sys.exit(0 if ok else 1)
PY
then
  echo "FAIL: fresh image does not contain the FAT32 signature" >&2
  exit 1
fi

rm -f "$SERIAL" "$MON" "$QLOG"
echo "booting $KERNEL (virtio-blk, ${IMG_MB} MiB raw image) ..."
tools/qemu -M virt -cpu cortex-a57 -m 1024 \
  -display none \
  -no-reboot \
  -drive "format=raw,file=$IMG,if=none,id=disk" \
  -device "virtio-blk-device,drive=disk" \
  -serial "file:$SERIAL" \
  -monitor "unix:$MON,server,nowait" \
  -kernel "$KERNEL" >"$QLOG" 2>&1 &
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
    if grep -qF -- "$pattern" "$SERIAL" 2>/dev/null; then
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

EXPECT_LINE="virtio-blk: ${EXPECT_SECTORS} Sektoren (${IMG_MB} MiB), lese/schreibe OK"
if ! wait_for "virtio-blk: " $((TIMEOUT * 5)); then
  echo "FAIL: no virtio-blk output within ${TIMEOUT}s" >&2
  tail -20 "$QLOG" >&2 || true
  tr -d '\r' < "$SERIAL" | tail -30 >&2 || true
  exit 1
fi
if ! wait_for "$EXPECT_LINE" $((TIMEOUT * 5)); then
  echo "FAIL: expected summary line missing: $EXPECT_LINE" >&2
  tr -d '\r' < "$SERIAL" | tail -40 >&2 || true
  exit 1
fi
if ! wait_for "virtio-blk: Sektor 0 FAT32-Signatur OK" 75; then
  echo "FAIL: FAT32 signature check failed" >&2
  tr -d '\r' < "$SERIAL" | tail -30 >&2 || true
  exit 1
fi
if ! wait_for "virtio-blk: Sektor 100 Schreib-/Lese-Roundtrip OK" 75; then
  echo "FAIL: sector-100 round-trip failed" >&2
  tr -d '\r' < "$SERIAL" | tail -30 >&2 || true
  exit 1
fi
if grep -aqF "EXCEPTION:" "$SERIAL"; then
  echo "FAIL: exception in the serial log" >&2
  tr -d '\r' < "$SERIAL" | grep -A8 -F "EXCEPTION:" >&2 || true
  exit 1
fi
if grep -aqiF "panic" "$SERIAL"; then
  echo "FAIL: panic in the serial log" >&2
  exit 1
fi

echo "----- virtio-blk serial lines -----"
tr -d '\r' < "$SERIAL" | grep -aF "virtio-blk:" || true
echo "-----------------------------------"

# Stop QEMU before reading the raw image back from the host.
cleanup
trap - EXIT INT TERM

# Persistence proof: the pattern written by the guest is in the host image.
if ! python3 - "$IMG" <<'PY'
import pathlib
import sys

data = pathlib.Path(sys.argv[1]).read_bytes()
expected = bytes((index ^ 0x5A) & 0xFF for index in range(512))
sector100 = data[100 * 512:101 * 512]
boot = data[:512]
roundtrip = sector100 == expected
fat = boot[510] == 0x55 and boot[511] == 0xAA and boot[82:87] == b"FAT32"
print(f"host sector 100 after test: {'OK' if roundtrip else 'FAIL'} (pattern 0x5A ^ index)")
print(f"host sector 0 after test  : {'OK' if fat else 'FAIL'} (unchanged FAT32 boot sector)")
sys.exit(0 if roundtrip and fat else 1)
PY
then
  echo "FAIL: host image verification failed" >&2
  exit 1
fi

echo ""
echo "PASS: virtio-blk read/write/flush round-trip persisted to the host image"
echo "      serial: $SERIAL"
echo "      image : $IMG"
