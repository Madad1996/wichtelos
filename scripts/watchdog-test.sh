#!/usr/bin/env bash
# End-to-end test for the GICv2 + timer-IRQ software watchdog.
#
# Builds the kernel with `--features watchdog-selftest`, which arms the 100 Hz
# timer IRQ and then deliberately blocks for 5 s without a heartbeat. The test
# verifies:
#
#   1. the GIC/timer IRQ is alive (`irq: 100 ticks (100 Hz timer)`),
#   2. after ~3 s the watchdog logs `watchdog: haengt seit ... ms, reboot`,
#   3. the bonus hung-task line carries the interrupted PC (`hung_task pc=`),
#   4. PSCI SYSTEM_RESET with QEMU `-no-reboot` ends the VM (or at least the
#      reset line is present),
#   5. the selftest does not fall through to `watchdog-selftest: FAIL` and the
#      log contains no exception/panic.
#
# usage: scripts/watchdog-test.sh [--timeout SEC] [--kernel ELF] [--out DIR]
#                                 [--no-build]
#
# The feature build goes into `$OUT/target`, so the default desktop/ESP kernel
# is untouched. Run as a managed background job: a cold QEMU boot takes
# 30-60 s without KVM.
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

KERNEL=""
OUT="build/watchdogtest"
TIMEOUT=200
DO_BUILD=1

while [ $# -gt 0 ]; do
  case "$1" in
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --kernel) KERNEL="$2"; DO_BUILD=0; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --no-build) DO_BUILD=0; shift ;;
    -h|--help)
      sed -n '2,26p' "$0" | sed 's/^# \{0,1\}//'
      exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

mkdir -p "$OUT"
OUT_ABS="$(cd "$OUT" && pwd)"
SERIAL="$OUT_ABS/serial.log"
QLOG="$OUT_ABS/qemu.log"

if [ "$DO_BUILD" -eq 1 ]; then
  echo "building kernel with --features watchdog-selftest ..."
  TARGET_DIR="$OUT_ABS/target"
  if ! (cd crates/kernel/kernel-boot && CARGO_TARGET_DIR="$TARGET_DIR" cargo build --release --features watchdog-selftest); then
    echo "FAIL: kernel build failed" >&2
    exit 1
  fi
  KERNEL="$TARGET_DIR/aarch64-unknown-none/release/rkos-kernel"
fi
if [ ! -f "$KERNEL" ]; then
  echo "FAIL: kernel ELF missing: $KERNEL" >&2
  exit 1
fi

rm -f "$SERIAL" "$QLOG"
echo "booting $KERNEL (watchdog-selftest, -no-reboot) ..."
tools/qemu -M virt -cpu cortex-a57 -m 1024 \
  -display none \
  -device ramfb \
  -no-reboot \
  -serial "file:$SERIAL" \
  -monitor none \
  -kernel "$KERNEL" >"$QLOG" 2>&1 &
QPID=$!

cleanup() {
  if kill -0 "$QPID" 2>/dev/null; then
    kill "$QPID" 2>/dev/null || true
  fi
  wait "$QPID" 2>/dev/null || true
}
trap cleanup EXIT INT TERM

wait_for() {
  local pattern="$1"
  local limit="$2"
  local waited=0
  while [ "$waited" -lt "$limit" ]; do
    if grep -qF -- "$pattern" "$SERIAL" 2>/dev/null; then
      return 0
    fi
    if ! kill -0 "$QPID" 2>/dev/null; then
      # QEMU may already have exited after the reset; keep checking the log.
      if grep -qF -- "$pattern" "$SERIAL" 2>/dev/null; then
        return 0
      fi
      return 1
    fi
    sleep 0.2
    waited=$((waited + 1))
  done
  return 1
}

fail() {
  echo "FAIL: $1" >&2
  tr -d '\r' < "$SERIAL" | tail -40 >&2 || true
  exit 1
}

if ! wait_for "watchdog: 100 Hz Timer-IRQ aktiv" $((TIMEOUT * 5)); then
  fail "watchdog start marker missing within ${TIMEOUT}s"
fi
if ! wait_for "watchdog-selftest: blockiere" 50; then
  fail "watchdog-selftest start marker missing"
fi
if ! wait_for "irq: 100 ticks (100 Hz timer)" $((TIMEOUT * 5)); then
  fail "no timer IRQ ticks (GIC/timer setup broken)"
fi
if ! wait_for "watchdog: haengt seit" 100; then
  fail "watchdog did not detect the 3 s hang"
fi
if ! wait_for "watchdog: hung_task pc=" 50; then
  fail "hung-task PC line missing"
fi
if ! wait_for ", reboot" 50; then
  fail "watchdog reboot line missing"
fi

# PSCI SYSTEM_RESET + -no-reboot should terminate QEMU. Give it a moment; the
# reset log line above is the primary evidence if the QEMU build keeps running.
RESET_EXITED=1
for _ in $(seq 1 50); do
  if ! kill -0 "$QPID" 2>/dev/null; then
    RESET_EXITED=0
    break
  fi
  sleep 0.2
done

if grep -aqF "watchdog-selftest: FAIL" "$SERIAL"; then
  fail "selftest fell through: the machine was not reset"
fi
if grep -aqF "EXCEPTION:" "$SERIAL"; then
  fail "exception in the serial log"
fi
if grep -aqiF "panic" "$SERIAL"; then
  fail "panic in the serial log"
fi

echo "----- watchdog / IRQ serial lines -----"
tr -d '\r' < "$SERIAL" | grep -aE "gic:|timer:.*IRQ|irq: [0-9]+ ticks|watchdog:|hung_task" || true
echo "---------------------------------------"
if [ "$RESET_EXITED" -eq 0 ]; then
  echo "QEMU terminated after PSCI SYSTEM_RESET (-no-reboot)"
else
  echo "note: QEMU was still running after the reset line; killing it"
fi

echo ""
echo "PASS: timer IRQ fired, watchdog detected the hang and requested a reboot"
echo "      serial: $SERIAL"
