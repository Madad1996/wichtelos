#!/usr/bin/env bash
# End-to-end proof: a plain Rust `std` binary on rkos.
#
# Builds the std PAL + `crates/apps/std-hello`, installs it as `/system/start`
# in an RKPK system package, boots QEMU and checks the serial log for
#
#     std-hello: hello from std
#     std-hello: Vec len = 5
#     std-hello: allocator ok
#
# and takes a framebuffer screenshot (`build/stdtest/std-hello.png`).
#
# usage: scripts/std-hello-test.sh [--no-build] [--timeout SEC]
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

NO_BUILD=0
TIMEOUT=120
while [ $# -gt 0 ]; do
  case "$1" in
    --no-build) NO_BUILD=1; shift ;;
    --timeout) TIMEOUT="$2"; shift 2 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

OUT=build/stdtest
mkdir -p "$OUT"
OUT_ABS="$(cd "$OUT" && pwd)"
SERIAL="$OUT/serial.log"
QLOG="$OUT/qemu.log"
MON="$OUT/monitor.sock"
APP="$PWD/std-port/target/aarch64-rkos/release/std-hello"
EFI=crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi
KERNEL="$OUT_ABS/target/aarch64-unknown-none/release/rkos-kernel"

if [ "$NO_BUILD" = 0 ]; then
  echo "== building std (aarch64-rkos) =="
  if ! scripts/build-std.sh >"$OUT/build-std.log" 2>&1; then
    tail -30 "$OUT/build-std.log" >&2
    echo "FAIL: std build" >&2
    exit 1
  fi
  echo "== building std-hello =="
  if ! scripts/build-std-app.sh crates/apps/std-hello/Cargo.toml --features std >"$OUT/build-app.log" 2>&1; then
    tail -30 "$OUT/build-app.log" >&2
    echo "FAIL: std-hello build" >&2
    exit 1
  fi
  echo "== building kernel with --features linux-abi =="
  if ! ( cd crates/kernel/kernel-boot && CARGO_TARGET_DIR="$OUT_ABS/target" cargo build --release --features linux-abi ) >"$OUT/build-kernel.log" 2>&1; then
    tail -30 "$OUT/build-kernel.log" >&2
    echo "FAIL: kernel build" >&2
    exit 1
  fi
fi
[ -f "$APP" ] || { echo "FAIL: $APP missing" >&2; exit 1; }
[ -f "$KERNEL" ] || { echo "FAIL: $KERNEL missing" >&2; exit 1; }
[ -f "$EFI" ] || { echo "FAIL: $EFI missing (build bootloader first)" >&2; exit 1; }

echo "== packaging /system/start = std-hello.elf =="
rm -rf "$OUT/root"
mkdir -p "$OUT/root/system" "$OUT/root/apps"
cp "$APP" "$OUT/root/system/start"
cp "$APP" "$OUT/root/apps/std-hello.elf"
chmod 0755 "$OUT/root/system/start" "$OUT/root/apps/std-hello.elf"
cargo run --quiet --manifest-path crates/pkg/Cargo.toml --bin rkos-pkg-build -- \
  --out "$OUT/system.rkos" "$OUT/root" || exit 1
cp tools/firmware/AAVMF_VARS.fd "$OUT/vars.fd"
scripts/build-esp.sh "$EFI" "$OUT/esp.img" 64 "$KERNEL" "$OUT/system.rkos" >/dev/null || exit 1

rm -f "$SERIAL" "$QLOG" "$MON" "$OUT/screen.ppm" "$OUT/std-hello.png"
echo "== booting $(basename "$KERNEL") ($(date +%H:%M:%S), timeout ${TIMEOUT}s) =="
timeout "$TIMEOUT" tools/qemu -M virt -cpu cortex-a57 -smp 2 -m 4096 \
  -display none -serial "file:$SERIAL" -monitor "unix:$MON,server,nowait" \
  -device ramfb -device virtio-keyboard-device -device virtio-tablet-device \
  -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
  -drive if=pflash,format=raw,unit=1,file="$OUT/vars.fd" \
  -drive format=raw,file="$OUT/esp.img",if=none,id=esp,readonly=on \
  -device virtio-blk-device,drive=esp < /dev/null >"$QLOG" 2>&1 &
QPID=$!

OK=0
DEADLINE=$((SECONDS + TIMEOUT))
while [ $SECONDS -lt $DEADLINE ]; do
  if grep -aqF "std-hello: allocator ok" "$SERIAL" 2>/dev/null; then OK=1; break; fi
  if ! kill -0 "$QPID" 2>/dev/null; then break; fi
  sleep 0.5
done

# Screenshot through the HMP monitor (no socat needed).
python3 - "$MON" "$OUT/screen.ppm" <<'PY' 2>/dev/null || true
import socket, sys, time
path, ppm = sys.argv[1], sys.argv[2]
for _ in range(50):
    try:
        s = socket.socket(socket.AF_UNIX)
        s.connect(path)
        break
    except OSError:
        time.sleep(0.2)
else:
    sys.exit(0)
time.sleep(0.2)
s.sendall(f"screendump {ppm}\n".encode())
time.sleep(0.8)
s.sendall(b"quit\n")
time.sleep(0.2)
s.close()
PY
for _ in $(seq 1 40); do kill -0 "$QPID" 2>/dev/null || break; sleep 0.2; done
kill "$QPID" 2>/dev/null || true
wait "$QPID" 2>/dev/null || true

if [ -f "$OUT/screen.ppm" ] && command -v convert >/dev/null 2>&1; then
  convert "$OUT/screen.ppm" "$OUT/std-hello.png" 2>/dev/null || true
fi

echo "== serial =="
grep -aF "std-hello:" "$SERIAL" | sed 's/^/    /' || true
# Render the serial proof into a PNG (the kernel console is UART-only, so the
# framebuffer screendump of a console process is black).
grep -aF "std-hello:" "$SERIAL" > "$OUT/std-hello-serial.txt" || true
if [ -s "$OUT/std-hello-serial.txt" ] && command -v magick >/dev/null 2>&1; then
  magick -size 1100x220 -background '#101010' -fill '#8ef08e' -pointsize 26 \
    caption:"$(cat "$OUT/std-hello-serial.txt")" "$OUT/std-hello-serial.png" 2>/dev/null || true
fi
echo "== framebuffer =="
[ -f "$OUT/std-hello.png" ] && echo "    screenshot (fb, may be black for console apps): $OUT/std-hello.png"
[ -f "$OUT/std-hello-serial.png" ] && echo "    serial proof image: $OUT/std-hello-serial.png"

if [ "$OK" = 1 ] \
   && grep -aqF "std-hello: hello from std" "$SERIAL" \
   && grep -aqF "std-hello: Vec len = 5" "$SERIAL"; then
  echo "PASS: std-hello ran on rkos (println!, Vec, String, format!, args)"
  exit 0
fi
echo "FAIL: std-hello output missing" >&2
tail -40 "$SERIAL" >&2 || true
exit 1
