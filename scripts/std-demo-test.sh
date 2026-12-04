#!/usr/bin/env bash
# QEMU end-to-end proof for the rkos Rust-std port (phase D):
#   * std-time-demo runs as /system/start (PID 1),
#   * prints the Instant delta and the RTC-based SystemTime,
#   * spawns /apps/std-hello.elf via std::process::Command,
#   * captures the child's stdout through a pipe and reports its exit status.
#
# Usage: scripts/std-demo-test.sh [--skip-build] [--timeout SEC]
#
# Exit 0 only when the serial log contains the demo marker and the child
# evidence (pid/args/env from std-hello, exit status 0).
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

OUT=build/std-demo
LOG="$OUT/serial.log"
SKIP=0
TIMEOUT=150
while [ $# -gt 0 ]; do
  case "$1" in
    --skip-build) SKIP=1; shift ;;
    --timeout) TIMEOUT="$2"; shift 2 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done
mkdir -p "$OUT"

say() { printf '%s\n' "$*"; }
fail() { say "STD-DEMO: FAIL - $*"; [ -f "$LOG" ] && { tr -d '\r' < "$LOG" | tail -40 >&2; }; exit 1; }

EFI=crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi
KERNEL=crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel

if [ "$SKIP" = 0 ]; then
  say "[1/5] building std + demos"
  scripts/build-std-demos.sh || fail "std/demo build"
  [ -f "$EFI" ] || (cd crates/bootloader && cargo build --release) || fail "bootloader build"
  [ -f "$KERNEL" ] || (cd crates/kernel/kernel-boot && cargo build --release) || fail "kernel build"
else
  [ -f build/std/std-time-demo.elf ] || fail "missing build/std/std-time-demo.elf"
  [ -f build/std/std-hello.elf ] || fail "missing build/std/std-hello.elf"
fi

say "[2/5] packing RKPK system package (std-time-demo as /system/start)"
rm -rf "$OUT/root"
mkdir -p "$OUT/root/system" "$OUT/root/apps" "$OUT/root/etc"
cp build/std/std-time-demo.elf "$OUT/root/system/start"
cp build/std/std-hello.elf "$OUT/root/apps/std-hello.elf"
chmod 0755 "$OUT/root/system/start" "$OUT/root/apps/std-hello.elf"
printf 'rkos std demo\n' > "$OUT/root/etc/motd"
cargo build --release --quiet --manifest-path crates/pkg/Cargo.toml --bin rkos-pkg-build \
  || fail "package tool build"
crates/pkg/target/release/rkos-pkg-build --out "$OUT/system.rkos" "$OUT/root" \
  || fail "package build"

say "[3/5] packing ESP"
scripts/build-esp.sh "$EFI" "$OUT/esp.img" 64 "$KERNEL" "$OUT/system.rkos" \
  || fail "ESP build"

say "[4/5] booting QEMU (UEFI, headless serial)"
rm -f "$LOG"
cp tools/firmware/AAVMF_VARS.fd "$OUT/vars.fd"
timeout "$TIMEOUT" tools/qemu -M virt -cpu cortex-a57 -smp 2 -m 4096 \
  -display none -serial "file:$LOG" -monitor none -no-reboot \
  -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
  -drive if=pflash,format=raw,unit=1,file="$OUT/vars.fd" \
  -drive format=raw,file="$OUT/esp.img",if=none,id=esp,readonly=on \
  -device virtio-blk-device,drive=esp < /dev/null > "${OUT}/qemu.log" 2>&1 &
QPID=$!

say "[5/5] waiting for the demo markers"
DEADLINE=$((SECONDS + TIMEOUT))
STATUS=1
while [ $SECONDS -lt $DEADLINE ]; do
  if grep -aqF "STD-TIME-DEMO OK" "$LOG" 2>/dev/null; then STATUS=0; break; fi
  if grep -aqF "STD-TIME-DEMO FAIL" "$LOG" 2>/dev/null; then STATUS=2; break; fi
  if ! kill -0 "$QPID" 2>/dev/null; then break; fi
  sleep 0.5
done
kill "$QPID" 2>/dev/null
wait "$QPID" 2>/dev/null

CLEAN=$(mktemp)
tr -d '\r' < "$LOG" > "$CLEAN" 2>/dev/null || true
echo "--- serial (std demo lines) ---"
grep -aE "std-time-demo|std-hello|STD-TIME-DEMO|rkos kernel|system\.rkos" "$CLEAN" | tail -40 || true
echo "-------------------------------"

[ "$STATUS" -eq 0 ] || fail "marker missing (status $STATUS)"

for pattern in \
  "std-time-demo: instant delta" \
  "std-time-demo: unix =" \
  "std-time-demo: child status = exit status: 0" \
  "std-time-demo: child exit code = Some(0)" \
  "std-hello: hello from std" \
  "std-hello: allocator ok" \
  "std-time-demo: direct spawn status=exit status: 0" \
  "STD-TIME-DEMO OK"; do
  grep -aqF "$pattern" "$CLEAN" || fail "missing serial marker: $pattern"
done

rm -f "$CLEAN"
say "PASS: std-time-demo proved Instant/SystemTime + Command/pipe child on rkos"
