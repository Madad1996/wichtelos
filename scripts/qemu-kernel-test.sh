#!/usr/bin/env bash
# Boot the bare-metal kernel ELF directly in QEMU (fast bring-up path, no UEFI).
#
# usage: scripts/qemu-kernel-test.sh [--expect PATTERN] [--timeout SEC]
#                                   [--input-file FILE] [--features LIST]
#                                   [--kernel ELF] [--log FILE]
#                                   [--ready PATTERN]
#
# Layering gate: the kernel must pass `scripts/check-layering.sh` (also run by
# scripts/smoke.sh) before a release image is built. That check rejects UI/theme
# policy (rkos_theme/Palette/Rgb/rkos_compositor/colour literals) in the kernel.
#
# With --input-file the script waits for the interactive shell prompt
# ("rkos:/>"), feeds the file line by line over the serial console, and then
# requires BOTH the expected pattern and a fresh prompt after the input. This
# proves that the shell actually consumed the input and returned to its loop.
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

EXPECT="rkos kernel"
TIMEOUT=20
KERNEL=crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel
LOG=build/qemu-kernel.log
INFILE=""
FEATURES=""
READY="rkos:/>"

while [ $# -gt 0 ]; do
  case "$1" in
    --expect) EXPECT="$2"; shift 2 ;;
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --kernel) KERNEL="$2"; shift 2 ;;
    --input-file) INFILE="$2"; shift 2 ;;
    --features) FEATURES="$2"; shift 2 ;;
    --log) LOG="$2"; shift 2 ;;
    --ready) READY="$2"; shift 2 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

if [ -n "$FEATURES" ]; then
  echo "building kernel with features: $FEATURES"
  if ! (cd crates/kernel/kernel-boot && cargo build --release --features "$FEATURES"); then
    echo "FAIL: kernel build with features '$FEATURES' failed" >&2
    exit 1
  fi
fi

if [ ! -f "$KERNEL" ]; then
  echo "FAIL: kernel ELF not found: $KERNEL (build it first)" >&2
  exit 1
fi

mkdir -p "$(dirname "$LOG")"
: > "$LOG"
FIFO="$LOG.stdin.$$"
rm -f "$FIFO"
mkfifo "$FIFO"
# Keep the FIFO open read-write: QEMU never sees EOF and opening cannot deadlock.
exec 9<>"$FIFO"

cleanup() {
  exec 9>&- 2>/dev/null || true
  rm -f "$FIFO"
}
trap cleanup EXIT

# -serial stdio (not -nographic) keeps the QEMU monitor out of the stream.
timeout "$TIMEOUT" tools/qemu -M virt -cpu cortex-a57 -m "${RKOS_RAM:-4096}" \
  -display none -serial stdio -monitor none -no-reboot \
  -kernel "$KERNEL" < "$FIFO" > "$LOG" 2>&1 &
QPID=$!

# Wait until PATTERN appears in the (growing) log.
wait_for() {
  local pattern="$1"
  local deadline="$2"
  while [ "$SECONDS" -lt "$deadline" ]; do
    if grep -qF -- "$pattern" "$LOG" 2>/dev/null; then
      return 0
    fi
    if ! kill -0 "$QPID" 2>/dev/null; then
      return 1
    fi
    sleep 0.2
  done
  return 1
}

# Wait until PATTERN appears in the log after byte offset $3.
wait_for_after() {
  local pattern="$1"
  local deadline="$2"
  local offset="$3"
  while [ "$SECONDS" -lt "$deadline" ]; do
    if grep -qF -- "$pattern" <(tail -c "+$((offset + 1))" "$LOG" 2>/dev/null); then
      return 0
    fi
    if ! kill -0 "$QPID" 2>/dev/null; then
      return 1
    fi
    sleep 0.2
  done
  return 1
}

OK=0
if [ -n "$INFILE" ]; then
  FEED_DEADLINE=$((SECONDS + TIMEOUT))
  if ! wait_for "$READY" "$FEED_DEADLINE"; then
    OK=1
    echo "FAIL: shell prompt '$READY' did not appear within ${TIMEOUT}s" >&2
  else
    # Wait until the log has settled (prompt fully written) before recording
    # the offset, so a half-written prompt cannot count as a "fresh" prompt.
    PREV=-1
    STABLE=0
    while [ "$STABLE" -lt 2 ]; do
      SIZE=$(stat -c %s "$LOG" 2>/dev/null || echo 0)
      if [ "$SIZE" = "$PREV" ]; then
        STABLE=$((STABLE + 1))
      else
        STABLE=0
        PREV=$SIZE
      fi
      sleep 0.15
    done
    OFFSET=$PREV
    echo "shell ready, feeding input from $INFILE"
    # LF only: strip CR so no empty lines / double Enter events are produced.
    # Write in small chunks to stay well below the PL011 16-byte RX FIFO.
    while IFS= read -r line || [ -n "$line" ]; do
      remaining="$line"
      while [ -n "$remaining" ]; do
        printf '%s' "${remaining:0:8}" >&9
        remaining="${remaining:8}"
        sleep 0.01
      done
      printf '\n' >&9
      sleep 0.05
    done < <(tr -d '\r' < "$INFILE")
    if ! wait_for_after "$READY" "$FEED_DEADLINE" "$OFFSET"; then
      OK=1
      echo "FAIL: shell did not return to the prompt after the input" >&2
    elif ! grep -qF -- "$EXPECT" "$LOG"; then
      OK=1
      echo "FAIL: '$EXPECT' not in kernel output" >&2
    fi
  fi
else
  DEADLINE=$((SECONDS + TIMEOUT))
  if ! wait_for "$EXPECT" "$DEADLINE"; then
    OK=1
    echo "FAIL: '$EXPECT' not in kernel output" >&2
  fi
fi

kill "$QPID" 2>/dev/null
wait "$QPID" 2>/dev/null

if [ "$OK" -ne 0 ]; then
  echo "----- serial log tail -----" >&2
  tr -d '\r' < "$LOG" | tail -40 >&2
  exit 1
fi

tr -d '\r' < "$LOG" | tail -60
echo "PASS: saw '$EXPECT'"
