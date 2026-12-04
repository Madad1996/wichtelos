#!/usr/bin/env bash
# Persistence end-to-end test for `/disk` (second virtio-blk, FAT32).
#
# Builds the UEFI ESP and a 32 MiB FAT32 data image, then boots QEMU **twice**:
#
# Boot 1 (UART/fbcon shell):
#   write /disk/hello.txt rkos
#   ls /disk          -> hello.txt
#   cat /disk/hello.txt -> rkos
# After shutdown the file must be visible in the host image (`mdir`/`mtype`).
#
# Boot 2 (same image):
#   cat /disk/hello.txt -> rkos     (persistence across reboot)
#
# PASS requires both the serial proof and the host-image proof.
#
# usage: scripts/disk-test.sh [--timeout SEC] [--out DIR] [--image FILE]
#                             [--no-build] [--kernel ELF] [--esp IMG]
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

TIMEOUT=200
OUT=build/disktest
IMG=build/disk.img
DO_BUILD=1
KERNEL=""
ESP=""
while [ $# -gt 0 ]; do
  case "$1" in
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --image) IMG="$2"; shift 2 ;;
    --no-build) DO_BUILD=0; shift ;;
    --kernel) KERNEL="$2"; DO_BUILD=0; shift 2 ;;
    --esp) ESP="$2"; shift 2 ;;
    -h|--help) sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

mkdir -p "$OUT"
OUT_ABS="$(cd "$OUT" && pwd)"
IMG_ABS="$(cd "$(dirname "$IMG")" 2>/dev/null && pwd)/$(basename "$IMG")" || IMG_ABS="$PWD/$IMG"
mkdir -p "$(dirname "$IMG_ABS")"
IMG_MB=32

if [ "$DO_BUILD" -eq 1 ]; then
  echo "== building kernel =="
  if ! (cd crates/kernel/kernel-boot && cargo build --release); then
    echo "FAIL: kernel build failed" >&2
    exit 1
  fi
  echo "== building bootloader =="
  if ! (cd crates/bootloader && cargo build --release); then
    echo "FAIL: bootloader build failed" >&2
    exit 1
  fi
  KERNEL=crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel
  EFI=crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi
  ESP="$OUT_ABS/esp.img"
  scripts/build-esp.sh "$EFI" "$ESP" 64 "$KERNEL" >/dev/null || exit 1
fi
[ -f "$KERNEL" ] || { echo "FAIL: kernel missing: $KERNEL" >&2; exit 1; }
[ -f "$ESP" ] || { echo "FAIL: ESP missing: $ESP" >&2; exit 1; }

for tool in mdir mcopy dd; do
  command -v "$tool" >/dev/null 2>&1 || { echo "FAIL: $tool missing" >&2; exit 1; }
done
if command -v mkfs.vfat >/dev/null 2>&1; then
  MKFS=mkfs.vfat
elif command -v mkfs.fat >/dev/null 2>&1; then
  MKFS=mkfs.fat
else
  echo "FAIL: mkfs.vfat/mkfs.fat missing" >&2
  exit 1
fi

echo "== creating a fresh ${IMG_MB} MiB FAT32 data image ($IMG_ABS) =="
rm -f "$IMG_ABS"
dd if=/dev/zero of="$IMG_ABS" bs=1M count="$IMG_MB" status=none
"$MKFS" -F 32 -n RKOSDATA "$IMG_ABS" >/dev/null 2>&1 || {
  echo "FAIL: mkfs -F 32 failed" >&2; exit 1;
}
if ! python3 - "$IMG_ABS" <<'PY'
import pathlib, sys
boot = pathlib.Path(sys.argv[1]).read_bytes()[:512]
ok = boot[510] == 0x55 and boot[511] == 0xAA and boot[82:87] == b"FAT32"
print(f"host data image: FAT32 {'OK' if ok else 'FAIL'}")
sys.exit(0 if ok else 1)
PY
then
  echo "FAIL: data image is not FAT32" >&2
  exit 1
fi

cp tools/firmware/AAVMF_VARS.fd "$OUT_ABS/vars.fd"
STATUS=0

# Feed one shell command in <=8 byte chunks (the PL011 RX FIFO is 16 bytes).
send_line() {
  local line="$1"
  local rest="$line"
  while [ -n "$rest" ]; do
    printf '%s' "${rest:0:8}" >&9
    rest="${rest:8}"
    sleep 0.08
  done
  printf '\n' >&9
  sleep 0.3
}

wait_log() {
  local log="$1" pattern="$2" limit="$3"
  local start=$SECONDS
  while [ $((SECONDS - start)) -lt "$limit" ]; do
    if grep -aqF -- "$pattern" "$log" 2>/dev/null; then
      return 0
    fi
    sleep 0.2
  done
  return 1
}

# Wait until a line consists only of `text` (the shell echo of a previous
# prompt would not match).
wait_exact_line() {
  local log="$1" text="$2" limit="$3"
  local start=$SECONDS
  while [ $((SECONDS - start)) -lt "$limit" ]; do
    if tr -d '\r' < "$log" 2>/dev/null | grep -qxF -- "$text"; then
      return 0
    fi
    sleep 0.2
  done
  return 1
}

# boot_shell LOG FIFO: start QEMU, wait for the UART shell prompt.
boot_shell() {
  local log="$1" fifo="$2"
  rm -f "$log" "$fifo"
  mkfifo "$fifo"
  exec 9<>"$fifo"
  tools/qemu -M virt -cpu cortex-a57 -smp 2 -m 2048 \
    -display none -no-reboot \
    -serial stdio \
    -device ramfb \
    -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
    -drive if=pflash,format=raw,unit=1,file="$OUT_ABS/vars.fd" \
    -drive format=raw,file="$ESP",if=none,id=esp,readonly=on \
    -device virtio-blk-device,drive=esp \
    -drive format=raw,file="$IMG_ABS",if=none,id=data \
    -device virtio-blk-device,drive=data \
    < "$fifo" > "$log" 2>&1 &
  QPID=$!
  export QPID
  if ! wait_log "$log" "rkos:/> " "$TIMEOUT"; then
    echo "FAIL: shell prompt missing (see $log)" >&2
    kill "$QPID" 2>/dev/null; wait "$QPID" 2>/dev/null
    exec 9>&-
    return 1
  fi
  return 0
}

stop_qemu() {
  kill "$QPID" 2>/dev/null
  ps -o pid= --ppid "$QPID" 2>/dev/null | xargs -r kill 2>/dev/null
  wait "$QPID" 2>/dev/null
  exec 9>&- 2>/dev/null || true
}

# --- boot 1: write + read through the shell --------------------------------
LOG1="$OUT_ABS/boot1.log"
FIFO1="$OUT_ABS/boot1.fifo"
echo "== boot 1: write /disk/hello.txt rkos =="
if ! boot_shell "$LOG1" "$FIFO1"; then
  STATUS=1
else
  send_line "write /disk/hello.txt rkos"
  sleep 0.8
  send_line "ls /disk"
  if ! wait_log "$LOG1" "hello.txt" 20; then
    echo "FAIL: ls /disk did not show hello.txt" >&2
    STATUS=1
  fi
  send_line "cat /disk/hello.txt"
  if ! wait_exact_line "$LOG1" "rkos" 20; then
    echo "FAIL: cat /disk/hello.txt did not print 'rkos'" >&2
    STATUS=1
  fi
  sleep 0.5
  stop_qemu
fi

echo "----- boot 1 disk lines -----"
tr -d '\r' < "$LOG1" | grep -aE "disk:|hello.txt|^rkos$" || true

echo "== host image check after boot 1 =="
MTOOLS_SKIP_CHECK=1 mdir -i "$IMG_ABS" ::/ > "$OUT_ABS/mdir1.txt" 2>&1 || true
cat "$OUT_ABS/mdir1.txt"
HOST_OK=0
if grep -qiE "HELLO[[:space:]]+TXT" "$OUT_ABS/mdir1.txt"; then
  HOST_OK=1
fi
if [ "$HOST_OK" = 1 ]; then
  if MTOOLS_SKIP_CHECK=1 mcopy -i "$IMG_ABS" ::/hello.txt "$OUT_ABS/hello.txt" >/dev/null 2>&1 ||
     MTOOLS_SKIP_CHECK=1 mcopy -i "$IMG_ABS" ::/HELLO.TXT "$OUT_ABS/hello.txt" >/dev/null 2>&1; then
    if [ "$(cat "$OUT_ABS/hello.txt")" = "rkos" ]; then
      echo "host: /hello.txt = 'rkos' OK"
    else
      echo "FAIL: host /hello.txt content is not 'rkos'" >&2
      HOST_OK=0; STATUS=1
    fi
  else
    echo "FAIL: mcopy could not extract /hello.txt" >&2
    HOST_OK=0; STATUS=1
  fi
fi
[ "$HOST_OK" = 1 ] || { echo "FAIL: /hello.txt not visible in host image" >&2; STATUS=1; }

# --- boot 2: same image, cat only ------------------------------------------
LOG2="$OUT_ABS/boot2.log"
FIFO2="$OUT_ABS/boot2.fifo"
echo "== boot 2: cat /disk/hello.txt (persistence across reboot) =="
if ! boot_shell "$LOG2" "$FIFO2"; then
  STATUS=1
else
  send_line "cat /disk/hello.txt"
  if wait_exact_line "$LOG2" "rkos" 20; then
    echo "boot 2: /disk/hello.txt = 'rkos' OK"
  else
    echo "FAIL: boot 2 could not read /disk/hello.txt" >&2
    STATUS=1
  fi
  sleep 0.5
  stop_qemu
fi

echo "----- boot 2 disk lines -----"
tr -d '\r' < "$LOG2" | grep -aE "disk:|^rkos$" || true

if [ "$STATUS" -eq 0 ]; then
  echo "PASS: /disk mounted, wrote via shell, survived reboot ($IMG_ABS)"
else
  echo "FAIL: see $LOG1 and $LOG2" >&2
fi
exit "$STATUS"
