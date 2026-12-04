#!/usr/bin/env bash
# End-to-end test: desktop apps are ELF binaries loaded from the initramfs.
#
# Boots the UEFI bootloader + kernel with QEMU `ramfb`, a virtio keyboard and a
# virtio tablet, then verifies:
#   1. the bootloader loaded `apps.rkos` and the kernel mounted it
#      (`fs: initramfs ... Dateien`),
#   2. `/bin/terminal.elf` was loaded and opened as a window
#      (`app: terminal.elf geladen`, `app: window open`),
#   3. the initial screenshot contains the terminal window,
#   4. clicking the `rkos` logo and the start menu entries `Sysinfo`/`Dateien`
#      loads `sysinfo.elf`/`files.elf` from the initramfs and shows the window
#      (screenshot text matching with `scripts/screenshot-text.py`),
#   5. clicking the `Terminal` entry opens another terminal window and typing `version`
#      over VNC prints `rkos 0.2.0 (kernel)` inside the window.
#
# usage: scripts/apps-fs-test.sh [--timeout SEC] [--out DIR] [--esp IMG]
#                                [--no-apps] [--no-build]
#
#   --no-apps  build an ESP *without* apps.rkos and verify the in-kernel
#              fallback (`app: eingebaute Terminal-App (Fallback)`).
#
# Artifacts (build/apps-test/ by default): serial.log, qemu.log,
#   screen-initial.png, screen-sysinfo.png, screen-files.png,
#   screen-version.png.
#
# The VNC server uses display :58 (RFB 5958) and a private monitor socket, so
# the dashboard on 5901 is untouched. Run as a managed background job: a cold
# QEMU boot takes 30-60 s without KVM.
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

TIMEOUT=220
OUT=build/apps-test
ESP=build/esp-apps-test.img
NO_APPS=0
DO_BUILD=1
VNC_DISPLAY=58
VNC_PORT=5958
while [ $# -gt 0 ]; do
  case "$1" in
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --esp) ESP="$2"; DO_BUILD=0; shift 2 ;;
    --no-apps) NO_APPS=1; shift ;;
    --no-build) DO_BUILD=0; shift ;;
    -h|--help) sed -n '2,32p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

OUT_ABS="$(pwd)/$OUT"
SERIAL="$OUT/serial.log"
QEMU_LOG="$OUT/qemu.log"
MON="$OUT_ABS/monitor.sock"
mkdir -p "$OUT"
rm -f "$SERIAL" "$QEMU_LOG" "$MON" "$OUT"/*.ppm "$OUT"/*.png
cp tools/firmware/AAVMF_VARS.fd "$OUT/vars.fd"

EFI=crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi
KERNEL=crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel

if [ "$DO_BUILD" = 1 ]; then
  echo "== building kernel =="
  (cd crates/kernel/kernel-boot && cargo build --release) || { echo "FAIL: kernel build" >&2; exit 1; }
  echo "== building bootloader =="
  (cd crates/bootloader && cargo build --release) || { echo "FAIL: bootloader build" >&2; exit 1; }
  if [ "$NO_APPS" = 1 ]; then
    scripts/build-esp.sh "$EFI" "$ESP" 64 "$KERNEL" none || exit 1
  else
    scripts/build-esp.sh "$EFI" "$ESP" 64 "$KERNEL" || exit 1
  fi
fi

# --- QEMU -------------------------------------------------------------------
rm -f "$MON"
tools/qemu -M virt -cpu cortex-a57 -smp 2 -m "${RKOS_RAM:-4096}" \
  -display "vnc=127.0.0.1:${VNC_DISPLAY}" \
  -monitor "unix:${MON},server,nowait" \
  -serial "file:${SERIAL}" \
  -device ramfb \
  -device virtio-keyboard-device \
  -device virtio-tablet-device \
  -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
  -drive if=pflash,format=raw,unit=1,file="$OUT/vars.fd" \
  -drive format=raw,file="$ESP",if=none,id=esp,readonly=on \
  -device virtio-blk-device,drive=esp \
  > "$QEMU_LOG" 2>&1 &
QPID=$!
DEADLINE=$((SECONDS + TIMEOUT))

cleanup() {
  kill "$QPID" 2>/dev/null
  ps -o pid= --ppid "$QPID" 2>/dev/null | xargs -r kill 2>/dev/null
  wait "$QPID" 2>/dev/null
}
trap cleanup EXIT

wait_for() {
  local pattern="$1"
  local limit="${2:-150}"
  local start=$SECONDS
  while [ $((SECONDS - start)) -lt "$limit" ]; do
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

shot() {
  local path="$1"
  python3 - "$MON" "$path" <<'PY'
import socket, sys, time
sock, path = sys.argv[1], sys.argv[2]
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(3.0)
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
PY
  [ -s "$path" ] || { echo "FAIL: screendump $path missing" >&2; return 1; }
  if command -v convert >/dev/null 2>&1; then
    convert "$path" "${path%.ppm}.png" 2>/dev/null || cp "$path" "${path%.ppm}.png"
  else
    cp "$path" "${path%.ppm}.png"
  fi
}

# Open the start menu with the `rkos` logo, then click the menu row `$1`.
# Row centres at 1024x768 with six entries:
#   594 Terminal, 618 Sysinfo, 642 Dateien, 666 GameBoy,
#   690 Einstellungen, 714 Editor.
click_launcher() {
  local y="$1"
  python3 scripts/vnc-mouse.py "$VNC_PORT" 30 753 1 30 753 0 >/dev/null
  sleep 0.4
  python3 scripts/vnc-mouse.py "$VNC_PORT" 108 "$y" 1 108 "$y" 0 >/dev/null
}

expect_screenshot_text() {
  local shot="$1"
  local text="$2"
  if python3 scripts/screenshot-text.py "$shot" "$text"; then
    return 0
  fi
  echo "FAIL: screenshot $shot does not contain '$text'" >&2
  return 1
}

STATUS=0

if [ "$NO_APPS" = 1 ]; then
  echo "== waiting for desktop fallback =="
  wait_for "app: eingebaute Terminal-App (Fallback)" 180 || { echo "FAIL: fallback app did not open" >&2; STATUS=1; }
  if grep -aqF "app: terminal.elf geladen" "$SERIAL"; then
    echo "FAIL: terminal.elf was loaded although the ESP has no apps.rkos" >&2
    STATUS=1
  fi
else
  echo "== waiting for initramfs and terminal.elf =="
  wait_for "fs: initramfs" 150 || { echo "FAIL: no initramfs mount log" >&2; STATUS=1; }
  wait_for "app: terminal.elf geladen" 150 || { echo "FAIL: terminal.elf not loaded" >&2; STATUS=1; }
  wait_for "app: window open" 30 || { echo "FAIL: terminal window not opened" >&2; STATUS=1; }
fi
wait_for "desktop: terminal window open" 60 || { echo "FAIL: desktop did not start" >&2; STATUS=1; }

sleep 1
shot "$OUT_ABS/screen-initial.ppm" || STATUS=1
if [ "$NO_APPS" = 1 ]; then
  expect_screenshot_text "$OUT_ABS/screen-initial.ppm" "rkos desktop terminal" || STATUS=1
else
  expect_screenshot_text "$OUT_ABS/screen-initial.ppm" "rkos desktop terminal" || STATUS=1
fi

if [ "$NO_APPS" = 0 ]; then
  echo "== opening the start menu: Sysinfo =="
  click_launcher 618
  if ! wait_for "app: sysinfo.elf geladen" 40; then
    echo "FAIL: sysinfo.elf was not loaded" >&2
    STATUS=1
  fi
  sleep 0.8
  shot "$OUT_ABS/screen-sysinfo.ppm" || STATUS=1
  expect_screenshot_text "$OUT_ABS/screen-sysinfo.ppm" "rkos systeminfo" || STATUS=1

  echo "== opening the start menu: Dateien =="
  click_launcher 642
  if ! wait_for "app: files.elf geladen" 40; then
    echo "FAIL: files.elf was not loaded" >&2
    STATUS=1
  fi
  sleep 0.8
  shot "$OUT_ABS/screen-files.ppm" || STATUS=1
  expect_screenshot_text "$OUT_ABS/screen-files.ppm" "Dateien" || STATUS=1
fi

echo "== opening the start menu: Terminal =="
click_launcher 594
if [ "$NO_APPS" = 0 ]; then
  if ! wait_for "desktop: terminal.elf als Fenster geoeffnet (Launcher)" 40; then
    echo "FAIL: start menu entry did not open a terminal ELF window" >&2
    STATUS=1
  fi
fi
sleep 0.8

echo "== typing 'version' over VNC =="
if ! python3 scripts/vnc-type.py "$VNC_PORT" "version" >/dev/null; then
  echo "FAIL: VNC typing failed" >&2
  STATUS=1
fi
sleep 1.2
shot "$OUT_ABS/screen-version.ppm" || STATUS=1
expect_screenshot_text "$OUT_ABS/screen-version.ppm" "rkos 0.2.0 (kernel)" || STATUS=1

if [ "$NO_APPS" = 0 ]; then
  echo "== typing 'ls /bin' (shell sees the initramfs read-only) =="
  if ! python3 scripts/vnc-type.py "$VNC_PORT" "ls /bin" >/dev/null; then
    echo "FAIL: VNC typing 'ls /bin' failed" >&2
    STATUS=1
  fi
  sleep 1.2
  shot "$OUT_ABS/screen-ls-bin.ppm" || STATUS=1
  expect_screenshot_text "$OUT_ABS/screen-ls-bin.ppm" "terminal.elf" || STATUS=1
  expect_screenshot_text "$OUT_ABS/screen-ls-bin.ppm" "sysinfo.elf" || STATUS=1
fi

echo "----- serial log tail -----"
tr -d '\r' < "$SERIAL" | tail -40

echo "----- checks -----"
if [ "$NO_APPS" = 1 ]; then
  echo "fallback: $(grep -acF 'app: eingebaute Terminal-App (Fallback)' "$SERIAL") in-kernel app log(s)"
else
  echo "initramfs: $(grep -aF 'fs: initramfs' "$SERIAL" | head -1)"
  echo "terminal:  $(grep -aF 'app: terminal.elf geladen' "$SERIAL" | head -1)"
  echo "sysinfo:   $(grep -aF 'app: sysinfo.elf geladen' "$SERIAL" | head -1)"
  echo "files:     $(grep -aF 'app: files.elf geladen' "$SERIAL" | head -1)"
fi

if [ "$STATUS" -eq 0 ]; then
  if [ "$NO_APPS" = 1 ]; then
    echo "PASS: fallback desktop without apps.rkos (screenshots: $OUT/screen-*.png)"
  else
    echo "PASS: desktop apps loaded from initramfs (screenshots: $OUT/screen-*.png)"
  fi
else
  echo "FAIL: see $SERIAL and $QEMU_LOG" >&2
fi
exit "$STATUS"
