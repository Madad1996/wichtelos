#!/usr/bin/env bash
# End-to-end test for the kernel emergency screen ("Notbildschirm").
#
# Builds the kernel and bootloader, packs an RKPK system package whose
# `/system/start` is a plain text file (not an ELF), boots the whole handover
# in QEMU (UEFI + ramfb) and verifies:
#
#   1. the serial log carries `fallback: rkos: Desktop konnte nicht starten`
#      and the `/system/start: ENOEXEC (execve)` detail,
#   2. the kernel halts with a drawn screen (HMP screendump),
#   3. the screenshot contains bright text pixels and the red accent/title,
#   4. the PNG is stored as build/emergency-screen.png.
#
# The screenshot is the artifact a user would see instead of a black monitor.
#
# usage: scripts/emergency-screen-test.sh [--timeout SEC] [--out DIR] [--no-build]
#
# Artifacts (under build/emergency-screen/):
#   serial.log, qemu.log, screen.ppm, system-broken.rkos
# and build/emergency-screen.png.
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

TIMEOUT=240
OUT=build/emergency-screen
DO_BUILD=1
while [ $# -gt 0 ]; do
  case "$1" in
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --no-build) DO_BUILD=0; shift ;;
    -h|--help) sed -n '2,25p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

EFI=crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi
KERNEL=crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel
mkdir -p "$OUT"
OUT_ABS="$(cd "$OUT" && pwd)"
SERIAL="$OUT_ABS/serial.log"
QLOG="$OUT_ABS/qemu.log"
MON="$OUT_ABS/monitor.sock"
PPM="$OUT_ABS/screen.ppm"
PNG="build/emergency-screen.png"
ESP="$OUT_ABS/esp.img"
PKG="$OUT_ABS/system-broken.rkos"

rm -f "$SERIAL" "$QLOG" "$MON" "$PPM" "$PNG" "$ESP" "$PKG"

if [ "$DO_BUILD" -eq 1 ]; then
  echo "== building kernel =="
  (cd crates/kernel/kernel-boot && cargo build --release --quiet) || {
    echo "FAIL: kernel build failed" >&2
    exit 1
  }
  echo "== building bootloader =="
  (cd crates/bootloader && cargo build --release --quiet) || {
    echo "FAIL: bootloader build failed" >&2
    exit 1
  }
fi
[ -f "$KERNEL" ] || { echo "FAIL: kernel ELF missing: $KERNEL" >&2; exit 1; }
[ -f "$EFI" ] || { echo "FAIL: bootloader EFI missing: $EFI" >&2; exit 1; }

# --- intentionally broken system package ------------------------------------
echo "== building broken system package =="
ROOT="$OUT_ABS/pkgroot"
rm -rf "$ROOT"
mkdir -p "$ROOT/system" "$ROOT/etc"
# This is *not* an ELF on purpose: the kernel's execve path must report
# ENOEXEC and paint the emergency screen.
printf '#!/bin/sh\n# broken on purpose: /system/start is not an ELF\necho nope\n' \
  > "$ROOT/system/start"
chmod 0755 "$ROOT/system/start"
printf 'emergency-screen test package\n' > "$ROOT/etc/motd"
cargo run --quiet --manifest-path crates/pkg/Cargo.toml --bin rkos-pkg-build -- \
  --out "$PKG" "$ROOT" || {
  echo "FAIL: package build failed" >&2
  exit 1
}

echo "== building ESP =="
scripts/build-esp.sh "$EFI" "$ESP" 64 "$KERNEL" "$PKG" || {
  echo "FAIL: ESP build failed" >&2
  exit 1
}

# --- boot -------------------------------------------------------------------
cp tools/firmware/AAVMF_VARS.fd "$OUT_ABS/vars.fd"
FIFO="$OUT_ABS/stdin.$$"
rm -f "$FIFO"
mkfifo "$FIFO"
# Keep the FIFO open for QEMU's lifetime (no EOF).
exec 9<>"$FIFO"
QPID=""
cleanup() {
  exec 9>&- 2>/dev/null || true
  if [ -n "$QPID" ]; then
    kill "$QPID" 2>/dev/null || true
    ps -o pid= --ppid "$QPID" 2>/dev/null | xargs -r kill 2>/dev/null || true
    wait "$QPID" 2>/dev/null || true
  fi
  rm -f "$MON" "$FIFO"
}
trap cleanup EXIT INT TERM

echo "booting broken /system/start (UEFI + ramfb) ..."
timeout "$TIMEOUT" tools/qemu -M virt -cpu cortex-a57 -smp 2 -m 4096 \
  -display none -serial stdio \
  -monitor "unix:${MON},server,nowait" \
  -device ramfb \
  -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
  -drive if=pflash,format=raw,unit=1,file="$OUT_ABS/vars.fd" \
  -drive format=raw,file="$ESP",if=none,id=esp,readonly=on \
  -device virtio-blk-device,drive=esp \
  -no-reboot <"$FIFO" >"$SERIAL" 2>"$QLOG" &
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

# Skip the five second boot menu as soon as it is visible on the serial line.
if wait_for "Boot-Menue"; then
  printf 'k' >&9 2>/dev/null || true
fi

FALLBACK_OK=0
ENOEXEC_OK=0
if wait_for "fallback: rkos: Desktop konnte nicht starten"; then
  FALLBACK_OK=1
fi
if [ "$FALLBACK_OK" = 1 ] && wait_for "ENOEXEC (execve)"; then
  ENOEXEC_OK=1
fi

# Give the framebuffer flush and QEMU's scanout a moment, then capture.
sleep 1
python3 - "$MON" "$PPM" <<'PY' || true
import pathlib
import socket
import sys
import time

monitor = pathlib.Path(sys.argv[1])
shot = pathlib.Path(sys.argv[2])
for _ in range(60):
    try:
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.settimeout(3.0)
        sock.connect(str(monitor))
        break
    except OSError:
        time.sleep(0.1)
else:
    print("screendump: monitor socket not reachable", file=sys.stderr)
    sys.exit(1)
try:
    sock.sendall(f"screendump {shot}\n".encode())
    time.sleep(0.5)
    try:
        sock.recv(65536)
    except OSError:
        pass
finally:
    sock.close()
for _ in range(60):
    if shot.exists() and shot.stat().st_size > 64:
        sys.exit(0)
    time.sleep(0.1)
print("screendump: file did not appear", file=sys.stderr)
sys.exit(1)
PY

# Stop QEMU once the screen is captured; the kernel halts on purpose.
if kill -0 "$QPID" 2>/dev/null; then
  kill "$QPID" 2>/dev/null || true
fi
wait "$QPID" 2>/dev/null || true
QPID=""

# --- verify screenshot ------------------------------------------------------
SHOT_OK=0
if [ -f "$PPM" ]; then
  if python3 - "$PPM" "$PNG" <<'PY'
import pathlib
import struct
import sys
import zlib

ppm_path, png_path = sys.argv[1], sys.argv[2]


def read_ppm(path):
    data = pathlib.Path(path).read_bytes()
    if not data.startswith(b"P6"):
        raise ValueError(f"not a binary P6 PPM: {data[:2]!r}")
    pos = 2
    fields = []
    while len(fields) < 3:
        while pos < len(data) and data[pos:pos + 1].isspace():
            pos += 1
        if data[pos:pos + 1] == b"#":
            while pos < len(data) and data[pos:pos + 1] != b"\n":
                pos += 1
            continue
        start = pos
        while pos < len(data) and not data[pos:pos + 1].isspace():
            pos += 1
        fields.append(int(data[start:pos]))
    pos += 1
    width, height, maxval = fields
    if maxval != 255:
        raise ValueError(f"unsupported PPM maxval {maxval}")
    pixels = data[pos:pos + width * height * 3]
    if len(pixels) < width * height * 3:
        raise ValueError("truncated PPM")
    return width, height, pixels


def png_chunk(kind, body):
    return struct.pack(">I", len(body)) + kind + body + struct.pack(
        ">I", zlib.crc32(kind + body) & 0xFFFFFFFF
    )


width, height, pixels = read_ppm(ppm_path)
stride = width * 3
raw = bytearray()
for y in range(height):
    raw.append(0)  # filter: none
    raw.extend(pixels[y * stride:(y + 1) * stride])
png = (
    b"\x89PNG\r\n\x1a\n"
    + png_chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
    + png_chunk(b"IDAT", zlib.compress(bytes(raw), 6))
    + png_chunk(b"IEND", b"")
)
pathlib.Path(png_path).write_bytes(png)

# Bright text and the red title/bar prove that the emergency screen was
# painted (a black or all-dark screen has neither).
bright = 0
red = 0
dark_bg = 0
for i in range(0, len(pixels), 3):
    r, g, b = pixels[i], pixels[i + 1], pixels[i + 2]
    if r > 180 and g > 180 and b > 180:
        bright += 1
    if r > 150 and g < 130 and b < 130:
        red += 1
    if 0x08 <= r <= 0x20 and 0x0a <= g <= 0x20 and 0x10 <= b <= 0x30:
        dark_bg += 1

print(f"screenshot: {width}x{height} ({pathlib.Path(png_path).stat().st_size} bytes)")
print(
    f"pixels    : bright={bright}, red={red}, dark-background={dark_bg} "
    f"(total {width * height})"
)
if bright < 1500:
    print(f"FAIL: too few bright text pixels ({bright} < 1500)", file=sys.stderr)
    sys.exit(1)
if red < 800:
    print(f"FAIL: red title/accent missing ({red} < 800)", file=sys.stderr)
    sys.exit(1)
if dark_bg < width * height // 2:
    print("FAIL: dark background missing", file=sys.stderr)
    sys.exit(1)
print("PASS: screenshot shows the emergency screen")
PY
  then
    SHOT_OK=1
  fi
fi

# --- report -----------------------------------------------------------------
echo "----- serial log tail -----"
tr -d '\r' < "$SERIAL" | grep -E "fallback:|exec /system/start|boot OK|Package|package|System-Paket|panic" | tail -20

STATUS=0
[ "$FALLBACK_OK" = 1 ] || { echo "FAIL: 'fallback: rkos: Desktop konnte nicht starten' missing" >&2; STATUS=1; }
[ "$ENOEXEC_OK" = 1 ] || { echo "FAIL: '/system/start: ENOEXEC (execve)' missing" >&2; STATUS=1; }
[ "$SHOT_OK" = 1 ] || { echo "FAIL: emergency screenshot missing or invalid" >&2; STATUS=1; }

if [ "$STATUS" -eq 0 ]; then
  echo ""
  echo "RESULT: PASS - broken /system/start -> visible kernel emergency screen"
  echo "        serial:  $SERIAL"
  echo "        screen:  $PNG"
fi
exit "$STATUS"
