#!/usr/bin/env bash
# Boot the OS image headless, optionally feed stdin, and capture the serial log.
# usage: scripts/qemu-test.sh --expect PATTERN [--input-file FILE] [--timeout SEC] [--esp IMG] [--log FILE]
#
# The UEFI console is mirrored to the serial port, so both directions work over stdio.
# Input is only injected once the guest prompt shows up: the firmware consumes
# anything sent during its own 20-40 s boot and would otherwise swallow our keys.
set -uo pipefail
cd "$(dirname "$0")/.."
EXPECT=""; INFILE=""; TIMEOUT=60; ESP=build/esp.img; LOG=build/qemu-serial.log
while [ $# -gt 0 ]; do
  case "$1" in
    --expect) EXPECT="$2"; shift 2 ;;
    --input-file) INFILE="$2"; shift 2 ;;
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --esp) ESP="$2"; shift 2 ;;
    --log) LOG="$2"; shift 2 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done
mkdir -p "$(dirname "$LOG")"
cp tools/firmware/AAVMF_VARS.fd build/vars-test.fd
: > "$LOG"

send_input() {
  local waited=0
  while [ "$waited" -lt 240 ]; do
    grep -qE -- 'rkos:/> |rkos> ' "$LOG" 2>/dev/null && break
    sleep 0.5
    waited=$((waited + 1))
  done
  sleep 1
  cat "$INFILE"
  printf '\r'
  sleep 1
}

# Keep stdin open for the lifetime of QEMU; inject the input file after the prompt.
{
  if [ -n "$INFILE" ]; then send_input; fi
  sleep "$TIMEOUT"
} | timeout $((TIMEOUT + 20)) tools/qemu -M virt -cpu cortex-a57 -smp 2 -m "${RKOS_RAM:-4096}" \
  -display none -serial stdio -monitor none \
  -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
  -drive if=pflash,format=raw,unit=1,file=build/vars-test.fd \
  -drive format=raw,file="$ESP",if=none,id=esp,readonly=on \
  -device virtio-blk-device,drive=esp \
  > "$LOG" 2>&1 &
QPID=$!

DEADLINE=$((SECONDS + TIMEOUT))
OK=1
if [ -n "$EXPECT" ]; then
  while [ $SECONDS -lt $DEADLINE ]; do
    if grep -qF -- "$EXPECT" "$LOG" 2>/dev/null; then OK=0; break; fi
    if ! kill -0 "$QPID" 2>/dev/null; then break; fi
    sleep 0.5
  done
else
  wait "$QPID"; OK=$?
fi
sleep 1
kill "$QPID" 2>/dev/null
ps -o pid= --ppid "$QPID" 2>/dev/null | xargs -r kill 2>/dev/null
wait "$QPID" 2>/dev/null
if [ "$OK" -ne 0 ]; then
  echo "FAIL: did not see '$EXPECT' within ${TIMEOUT}s" >&2
  tr -d '\r' < "$LOG" | tail -30 >&2
  exit 1
fi
tr -d '\r' < "$LOG" | tail -n 30
echo "PASS: saw '$EXPECT'"
