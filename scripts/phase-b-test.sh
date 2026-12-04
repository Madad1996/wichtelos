#!/usr/bin/env bash
# Phase B acceptance: /dev/fb0 mmap + pixel, /dev/input0 wire read via a key
# injected with the QEMU monitor, /init start and execve.
#
# usage: scripts/phase-b-test.sh [--skip-build]
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

OUT=build/phase-b
LOG="$OUT/serial.log"
MON="$(pwd)/$OUT/monitor.sock"
KERNEL=crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel
EFI=crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi
SKIP=0
[ "${1:-}" = "--skip-build" ] && SKIP=1
mkdir -p "$OUT"

say() { printf '%s\n' "$*"; }
fail() { say "PHASE-B: FAIL - $*"; exit 1; }

if [ "$SKIP" = 0 ]; then
  say "[1/5] building userland test program"
  rustc --target aarch64-unknown-linux-musl -O -C panic=abort -C strip=symbols \
    -C linker=aarch64-linux-gnu-gcc \
    -o crates/usermode/testdata/phase-b crates/usermode/testdata/phase-b.rs \
    || fail "userland build"
  say "[2/5] building kernel (--features linux-abi)"
  (cd crates/kernel/kernel-boot && cargo build --release --features linux-abi) \
    || fail "kernel build"
  [ -f "$EFI" ] || (cd crates/bootloader && cargo build --release) || fail "bootloader build"
  (cd crates/initramfs && cargo build --release --quiet --bin rkos-initramfs-build) \
    || fail "initramfs tool build"
fi

say "[3/5] packing RKPK system package"
[ -f .cache/usermode-test/bin/hello ] || fail "missing .cache/usermode-test/bin/hello (harness fixture)"
rm -rf "$OUT/root"
mkdir -p "$OUT/root/system"
cp crates/usermode/testdata/phase-b "$OUT/root/system/start"
cp crates/usermode/testdata/phase-b "$OUT/root/system/fb-deny"
cp .cache/usermode-test/bin/hello "$OUT/root/system/hello"
(cd crates/pkg && cargo build --release --quiet --bin rkos-pkg-build) || fail "pkg tool build"
crates/pkg/target/release/rkos-pkg-build --out "$OUT/system.rkos" "$OUT/root" || fail "package build"

say "[4/5] packing ESP"
scripts/build-esp.sh "$EFI" "$OUT/esp.img" 64 "$KERNEL" "$OUT/system.rkos" \
  || fail "ESP build"

say "[5/5] booting QEMU (ramfb + virtio-keyboard)"
rm -f "$LOG" "$MON"
timeout 70 tools/qemu -M virt -cpu cortex-a57 -smp 2 -m 4096 \
  -display none -serial "file:$LOG" -monitor "unix:$MON,server,nowait" \
  -device ramfb -device virtio-keyboard-device \
  -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
  -drive if=pflash,format=raw,unit=1,file=build/linux-abi/vars.fd \
  -drive format=raw,file="$OUT/esp.img",if=none,id=esp,readonly=on \
  -device virtio-blk-device,drive=esp < /dev/null >/dev/null 2>&1 &
QPID=$!

# Wait until /init is polling input, then inject a key over the monitor.
for _ in $(seq 1 30); do
  sleep 1
  grep -aqF "phase-b: waiting for input event" "$LOG" 2>/dev/null && break
done
python3 - "$MON" <<'PY' || true
import socket, sys, time
mon = sys.argv[1]
for _ in range(30):
    try:
        s = socket.socket(socket.AF_UNIX)
        s.connect(mon)
        break
    except OSError:
        time.sleep(0.2)
else:
    print("phase-b: monitor not reachable")
    sys.exit(0)
time.sleep(0.2)
try:
    s.recv(4096)
except OSError:
    pass
s.sendall(b"sendkey a\n")
time.sleep(0.4)
s.sendall(b"sendkey b\n")
s.close()
PY

for _ in $(seq 1 20); do
  sleep 1
  grep -aqF "phase-b: test OK" "$LOG" 2>/dev/null && break
  grep -aqF "phase-b: FAIL" "$LOG" 2>/dev/null && break
done
kill "$QPID" 2>/dev/null || true
wait "$QPID" 2>/dev/null || true

say "--- serial evidence ---"
grep -aE "proc: /dev|proc: exec /init|phase-b:|hello from linux abi|proc: test OK" "$LOG" | tail -25

ok=1
for marker in \
  "phase-b: fb0 mmap + pixel write/read OK" \
  "phase-b: input record" \
  "phase-b: write access denied OK" \
  "hello from linux abi" \
  "proc: test OK"; do
  if grep -aqF "$marker" "$LOG"; then
    say "OK   $marker"
  else
    say "MISS $marker"
    ok=0
  fi
done
if [ "$ok" = 1 ]; then
  say "PHASE-B: PASS"
  exit 0
fi
fail "one or more markers missing (see $LOG)"
