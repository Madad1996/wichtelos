#!/usr/bin/env bash
# QEMU proof for the rkos `std::fs` PAL (`std-port/demos/std-fs-demo`).
#
# Builds the demo with the private rkos std toolchain (std-port/toolchain,
# set up by scripts/build-std.sh), packs it as `/system/start` in an RKPK
# package together with `/etc/motd` and `/apps/hello`, boots the kernel with
# that package and checks the serial log for:
#
#   motd: ...            (read /etc/motd)
#   tmp roundtrip: ok    (write + read /tmp/x)
#   apps: [...]          (getdents64 on /apps)
#   STD-FS-DEMO OK
#
# Exit codes: 0 = PASS, 1 = FAIL, 2 = SKIP (std toolchain/build not ready).
#
# usage: scripts/std-fs-demo.sh [--timeout SEC] [--no-build] [--keep]
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

TIMEOUT=180
DO_BUILD=1
KEEP=0
while [ $# -gt 0 ]; do
  case "$1" in
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --no-build) DO_BUILD=0; shift ;;
    --keep) KEEP=1; shift ;;
    -h|--help) sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "std-fs-demo: unknown argument: $1" >&2; exit 2 ;;
  esac
done

TC=std-port/toolchain
TARGET=std-port/targets/aarch64-rkos.json
DEMO=std-port/target/aarch64-rkos/release/std-fs-demo
OUT=build/std-fs-demo
ESP="$OUT/esp.img"
ARCHIVE="$OUT/system.rkos"
SERIAL="$OUT/serial.log"
EFI=crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi
KERNEL=crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel

mkdir -p "$OUT"
rm -f "$SERIAL" "$OUT"/*.ppm

if [ ! -x "$TC/bin/cargo" ] || [ ! -f "$TC/lib/rustlib/src/rust/library/std/src/sys/fs/rkos.rs" ]; then
  echo "std-fs-demo: SKIP: std toolchain/source not staged; run scripts/build-std.sh first" >&2
  exit 2
fi

if [ "$DO_BUILD" = 1 ]; then
  echo "== building std-fs-demo (build-std) =="
  RUSTC="$PWD/$TC/bin/rustc" CARGO_TARGET_DIR="$PWD/std-port/target" \
    "./$TC/bin/cargo" build \
      --manifest-path std-port/demos/std-fs-demo/Cargo.toml \
      --release -Z json-target-spec \
      -Z build-std=std,panic_abort \
      -Z build-std-features=compiler-builtins-mem \
      --target "$PWD/$TARGET" || { echo "FAIL: demo build" >&2; exit 1; }
fi
[ -f "$DEMO" ] || { echo "FAIL: $DEMO missing" >&2; exit 1; }

echo "== packaging $ARCHIVE =="
ROOT="$OUT/root"
rm -rf "$ROOT"
mkdir -p "$ROOT/system" "$ROOT/apps" "$ROOT/etc"
cp "$DEMO" "$ROOT/system/start"
chmod 0755 "$ROOT/system/start"
printf 'rkos 0.2.0 - std::fs Demo (std-fs-demo)\n' > "$ROOT/etc/motd"
if [ -f tools/busybox/aarch64/hello ]; then
  cp tools/busybox/aarch64/hello "$ROOT/apps/hello"
else
  printf 'not an elf\n' > "$ROOT/apps/hello"
fi
chmod 0755 "$ROOT/apps/hello"
cargo run --quiet --manifest-path crates/pkg/Cargo.toml --bin rkos-pkg-build -- \
  --out "$PWD/$ARCHIVE" "$PWD/$ROOT" || { echo "FAIL: package build" >&2; exit 1; }

[ -f "$EFI" ] && [ -f "$KERNEL" ] || {
  echo "FAIL: kernel/bootloader missing (build them first)" >&2
  exit 1
}
echo "== building ESP =="
scripts/build-esp.sh "$EFI" "$ESP" 64 "$KERNEL" "$ARCHIVE" >"$OUT/build-esp.log" 2>&1 \
  || { echo "FAIL: build-esp.sh (see $OUT/build-esp.log)" >&2; exit 1; }

echo "== booting QEMU (timeout ${TIMEOUT}s) =="
cp tools/firmware/AAVMF_VARS.fd "$OUT/vars.fd"
tools/qemu -M virt -cpu cortex-a57 -smp 2 -m "${RKOS_RAM:-4096}" \
  -display none -serial "file:$SERIAL" -monitor none -device ramfb \
  -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
  -drive if=pflash,format=raw,unit=1,file="$OUT/vars.fd" \
  -drive format=raw,file="$ESP",if=none,id=esp,readonly=on \
  -device virtio-blk-device,drive=esp \
  > "$OUT/qemu.log" 2>&1 &
QPID=$!
cleanup() {
  kill "$QPID" 2>/dev/null
  ps -o pid= --ppid "$QPID" 2>/dev/null | xargs -r kill 2>/dev/null
  wait "$QPID" 2>/dev/null
}
trap cleanup EXIT
if [ "$KEEP" = 0 ]; then :; fi

START=$SECONDS
while [ $((SECONDS - START)) -lt "$TIMEOUT" ]; do
  if ! kill -0 "$QPID" 2>/dev/null; then break; fi
  if grep -qF "STD-FS-DEMO OK" "$SERIAL" 2>/dev/null; then
    echo "PASS: std::fs demo"
    grep -E "STD-FS-DEMO|motd:|tmp roundtrip|apps:|metadata:|mkdirat:" "$SERIAL" | tail -10
    exit 0
  fi
  if grep -qF "STD-FS-DEMO FAIL" "$SERIAL" 2>/dev/null; then
    echo "FAIL: demo reported failures" >&2
    grep -E "STD-FS-DEMO|motd:|tmp roundtrip|apps:|metadata:|mkdirat:" "$SERIAL" | tail -10 >&2
    exit 1
  fi
  if grep -qE "EXCEPTION:|KERNEL PANIC|panic|panicked at" "$SERIAL" 2>/dev/null; then
    echo "FAIL: kernel/demo panic" >&2
    grep -E "EXCEPTION:|panic|proc:" "$SERIAL" | tail -15 >&2
    exit 1
  fi
  sleep 0.3
done
echo "FAIL: timeout without STD-FS-DEMO OK (log: $SERIAL)" >&2
tail -20 "$SERIAL" >&2
exit 1
