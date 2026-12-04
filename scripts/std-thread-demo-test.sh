#!/usr/bin/env bash
# QEMU end-to-end proof for the rkos Rust-std threads/sync/TLS PAL (phase C):
#   * std-thread-demo runs as /system/start (PID 1),
#   * spawns 2 OS threads via `clone(CLONE_VM|CLONE_THREAD)`,
#   * both increment a shared `Arc<Mutex<u32>>` 1000 times each,
#   * exercises `thread_local!`, `Once`, `RwLock` and a `Barrier` (Condvar),
#   * joins both threads and prints `total=2000` + `PASS`.
#
# Exit 0 only when the serial log contains the PASS marker *and* the concrete
# evidence lines. Without kernel thread support the demo aborts at the first
# `thread::spawn`; this script then FAILs with the serial tail.
#
# Usage: scripts/std-thread-demo-test.sh [--skip-build] [--timeout SEC]
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

OUT=build/std-thread-demo
LOG="$OUT/serial.log"
SKIP=0
TIMEOUT=180
while [ $# -gt 0 ]; do
  case "$1" in
    --skip-build) SKIP=1; shift ;;
    --timeout) TIMEOUT="$2"; shift 2 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done
mkdir -p "$OUT"

say() { printf '%s\n' "$*"; }
fail() { say "STD-THREAD-DEMO: FAIL - $*"; [ -f "$LOG" ] && { tr -d '\r' < "$LOG" | tail -60 >&2; }; exit 1; }

EFI=crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi
KERNEL=crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel

if [ "$SKIP" = 0 ]; then
  say "[1/5] building std + demos"
  scripts/build-std-demos.sh || fail "std/demo build"
  [ -f "$EFI" ] || (cd crates/bootloader && cargo build --release) || fail "bootloader build"
  [ -f "$KERNEL" ] || (cd crates/kernel/kernel-boot && cargo build --release) || fail "kernel build"
else
  [ -f build/std/std-thread-demo.elf ] || fail "missing build/std/std-thread-demo.elf"
fi

say "[2/5] packing RKPK system package (std-thread-demo as /system/start)"
rm -rf "$OUT/root"
mkdir -p "$OUT/root/system" "$OUT/root/etc"
cp build/std/std-thread-demo.elf "$OUT/root/system/start"
chmod 0755 "$OUT/root/system/start"
printf 'rkos std thread demo\n' > "$OUT/root/etc/motd"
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

say "[5/5] waiting for the thread demo markers"
DEADLINE=$((SECONDS + TIMEOUT))
STATUS=1
while [ $SECONDS -lt $DEADLINE ]; do
  if grep -aqF "std-thread-demo: PASS" "$LOG" 2>/dev/null; then STATUS=0; break; fi
  if ! kill -0 "$QPID" 2>/dev/null; then break; fi
  sleep 0.5
done
kill "$QPID" 2>/dev/null
wait "$QPID" 2>/dev/null

CLEAN=$(mktemp)
tr -d '\r' < "$LOG" > "$CLEAN" 2>/dev/null || true
echo "--- serial (std-thread-demo lines) ---"
grep -aE "std-thread-demo|proc: thread|proc: futex|rkos kernel|system\.rkos" "$CLEAN" | tail -60 || true
echo "--------------------------------------"

[ "$STATUS" -eq 0 ] || fail "PASS marker missing (status $STATUS)"

for pattern in \
  "std-thread-demo: start (workers=2, increments=1000)" \
  "std-thread-demo: worker 0 running" \
  "std-thread-demo: worker 1 running" \
  "std-thread-demo: worker 0 done" \
  "std-thread-demo: worker 1 done" \
  "std-thread-demo: total=2000" \
  "std-thread-demo: PASS"; do
  grep -aqF "$pattern" "$CLEAN" || fail "missing serial marker: $pattern"
done

rm -f "$CLEAN"
say "PASS: std-thread-demo proved clone/futex/join + TLS + Once/RwLock/Condvar on rkos"
