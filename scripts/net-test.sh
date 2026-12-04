#!/usr/bin/env bash
# End-to-end network test for rkos: virtio-net + rkos-net (smoltcp) in QEMU.
#
# Pipeline:
#   1. run the rkos-net host tests (smoltcp loopback + virtual cable),
#   2. build the kernel with the `net-selftest` feature (which must bring up
#      virtio-net and rkos-net) and the bootloader,
#   3. build a private ESP,
#   4. boot QEMU with `-netdev user,hostfwd=tcp::5555-:5555` and
#      `-device virtio-net-device`,
#   5. check the serial log for the ICMP ping and the TCP listener, then
#      connect from the host and verify the TCP echo.
#
# Feature tolerance (the kernel glue is owned by another agent):
#   PASS  the guest logged the ping and the host received the TCP echo
#   SKIP  the kernel feature / the rkos-net glue is not there yet, or QEMU
#         has no virtio-net device; the driver-only ARP selftest is reported
#   FAIL  host tests, build, panic, or a partial network bring-up
#
# usage: scripts/net-test.sh [--timeout SEC] [--port PORT] [--skip-build]
#                            [--skip-host-tests] [--log FILE] [--esp IMG]
#
# Exit codes: 0 = PASS or SKIP, 1 = FAIL.
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

TIMEOUT=200
PORT=5555
SKIP_BUILD=0
SKIP_HOST_TESTS=0
OUTDIR=build/net-test
ESP="$OUTDIR/esp.img"
LOG="$OUTDIR/serial.log"
while [ $# -gt 0 ]; do
  case "$1" in
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --port) PORT="$2"; shift 2 ;;
    --skip-build) SKIP_BUILD=1; shift ;;
    --skip-host-tests) SKIP_HOST_TESTS=1; shift ;;
    --log) LOG="$2"; shift 2 ;;
    --esp) ESP="$2"; shift 2 ;;
    -h|--help) sed -n '2,35p' "$0"; exit 0 ;;
    *) echo "net-test: unknown argument: $1" >&2; exit 2 ;;
  esac
done

EFI=crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi
KERNEL=crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel
SUMMARY="$OUTDIR/summary.txt"
OUTDIR_ABS="$(pwd)/$OUTDIR"
mkdir -p "$OUTDIR" "$(dirname "$LOG")"
: > "$LOG"

RESULT=""
REASON=""
PING_LINE=""
PING_OK=0
TCP_READY=0
TCP_OK=0
DRIVER_OK=0
GLUE_PRESENT=0
QPID=""

cleanup() {
  if [ -n "$QPID" ]; then
    kill "$QPID" 2>/dev/null || true
    for child in $(ps -o pid= --ppid "$QPID" 2>/dev/null || true); do
      kill "$child" 2>/dev/null || true
    done
    wait "$QPID" 2>/dev/null || true
  fi
}
trap cleanup EXIT INT TERM

say() { echo "== $*"; }
fail() { RESULT=FAIL; REASON="$*"; }
skip() { RESULT=SKIP; REASON="$*"; }

# ---------------------------------------------------------------------------
# 0. Host tests (loopback + virtual cable, no hardware).
# ---------------------------------------------------------------------------
if [ "$SKIP_HOST_TESTS" = 0 ]; then
  say "[1/5] rkos-net host tests"
  if (cd crates/net && cargo test --target x86_64-unknown-linux-gnu 2>&1 \
        | tee "$OUTDIR_ABS/host-tests.log" | grep -E "running [0-9]+ tests|test result" | tail -8); then
    say "host tests OK"
  else
    fail "rkos-net host tests failed (see $OUTDIR/host-tests.log)"
  fi
fi

# ---------------------------------------------------------------------------
# 1. Detect the kernel side.
# ---------------------------------------------------------------------------
if [ -z "$RESULT" ]; then
  if grep -q 'net-selftest' crates/kernel/kernel/Cargo.toml 2>/dev/null &&
     grep -q 'net-selftest' crates/kernel/kernel-boot/Cargo.toml 2>/dev/null; then
    say "[2/5] kernel feature net-selftest present"
  else
    skip "kernel feature 'net-selftest' is missing (kernel glue not merged yet)"
  fi
fi
if [ -z "$RESULT" ]; then
  if grep -qE 'rkos[-_]net' crates/kernel/kernel/Cargo.toml 2>/dev/null ||
     grep -rqE 'net: (ping|tcp echo)' crates/kernel/kernel/src 2>/dev/null; then
    GLUE_PRESENT=1
    say "rkos-net glue detected in the kernel"
  else
    say "rkos-net glue not detected: kernel feature net-selftest is present but empty"
  fi
fi

# ---------------------------------------------------------------------------
# 2. Build kernel + bootloader.
# ---------------------------------------------------------------------------
if [ -z "$RESULT" ]; then
  if [ "$SKIP_BUILD" = 1 ]; then
    say "[3/5] build skipped (--skip-build)"
  else
    say "[3/5] building kernel (features: net-selftest) + bootloader"
    if ! (cd crates/kernel/kernel-boot && cargo build --release --features net-selftest \
            2>&1 | tee "$OUTDIR_ABS/kernel-build.log") >/dev/null; then
      fail "kernel build failed (see $OUTDIR/kernel-build.log)"
    elif ! (cd crates/bootloader && cargo build --release 2>&1 \
            | tee "$OUTDIR_ABS/bootloader-build.log") >/dev/null; then
      fail "bootloader build failed (see $OUTDIR/bootloader-build.log)"
    fi
  fi
fi
if [ -z "$RESULT" ]; then
  for f in "$EFI" "$KERNEL"; do
    [ -f "$f" ] || fail "missing build artifact $f"
  done
fi

# ---------------------------------------------------------------------------
# 3. Private ESP with a minimal RKPK system package.
#
# The bootloader (BootInfo v3) refuses to start the kernel without
# \EFI\BOOT\system.rkos. The net selftest does not need apps, but it needs a
# package: `/system/start` is the tiny syscall-hello ELF; the kernel runs its
# net selftest before the normal boot path anyway.
# ---------------------------------------------------------------------------
if [ -z "$RESULT" ]; then
  say "[4/5] building minimal RKPK package + ESP ($ESP)"
  PKG="$OUTDIR/system.rkos"
  ROOT="$OUTDIR/package-root"
  rm -rf "$ROOT"
  mkdir -p "$ROOT/system" "$ROOT/etc"
  cp tools/busybox/aarch64/syscall-hello "$ROOT/system/start"
  chmod 0755 "$ROOT/system/start"
  printf 'rkos net-test placeholder package\n' > "$ROOT/etc/motd"
  if ! cargo run --quiet --manifest-path crates/pkg/Cargo.toml --bin rkos-pkg-build -- \
        --out "$PKG" "$ROOT" >"$OUTDIR/pkg-build.log" 2>&1; then
    fail "rkos-pkg-build failed (see $OUTDIR/pkg-build.log)"
  elif ! scripts/build-esp.sh "$EFI" "$ESP" 64 "$KERNEL" "$PKG" \
        >"$OUTDIR/build-esp.log" 2>&1; then
    fail "build-esp.sh failed (see $OUTDIR/build-esp.log)"
  fi
fi

# ---------------------------------------------------------------------------
# 4. QEMU with user networking and host port forward.
# ---------------------------------------------------------------------------
if [ -z "$RESULT" ]; then
  say "[5/5] booting QEMU (timeout ${TIMEOUT}s, hostfwd tcp:127.0.0.1:$PORT)"
  # Kill a leftover QEMU that still uses our private ESP.
  if command -v pgrep >/dev/null 2>&1; then
    for stale in $(pgrep -f "tools/qemu.*$ESP" 2>/dev/null || true); do
      [ "$stale" = "$$" ] && continue
      kill "$stale" 2>/dev/null || true
    done
  fi
  cp tools/firmware/AAVMF_VARS.fd "$OUTDIR/vars.fd"
  timeout $((TIMEOUT + 30)) tools/qemu \
    -M virt -cpu cortex-a57 -smp 2 -m "${RKOS_RAM:-4096}" \
    -display none -serial "file:$LOG" -monitor none -device ramfb \
    -netdev "user,id=net0,hostfwd=tcp:127.0.0.1:$PORT-:$PORT" \
    -device virtio-net-device,netdev=net0 \
    -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
    -drive if=pflash,format=raw,unit=1,file="$OUTDIR/vars.fd" \
    -drive format=raw,file="$ESP",if=none,id=esp,readonly=on \
    -device virtio-blk-device,drive=esp &
  QPID=$!

  DEADLINE=$(( $(date +%s) + TIMEOUT ))
  BOOT_SEEN_AT=""
  while [ "$(date +%s)" -lt "$DEADLINE" ]; do
    kill -0 "$QPID" 2>/dev/null || break
    if grep -qF "rkos kernel: boot OK" "$LOG" 2>/dev/null && [ -z "$BOOT_SEEN_AT" ]; then
      BOOT_SEEN_AT="$(date +%s)"
    fi
    if grep -qF "ARP reply von 10.0.2.2" "$LOG" 2>/dev/null; then
      DRIVER_OK=1
    fi
    if grep -qF "net: ping 10.0.2.2 ok" "$LOG" 2>/dev/null; then
      PING_OK=1
      PING_LINE="$(grep -aF "net: ping 10.0.2.2 ok" "$LOG" | head -1)"
    fi
    if grep -qF "net: tcp echo auf $PORT bereit" "$LOG" 2>/dev/null; then
      TCP_READY=1
      break
    fi
    if grep -qE "net:.*(failed|Fehler|error)|EXCEPTION:|panicked at|KERNEL PANIC" "$LOG" 2>/dev/null; then
      fail "kernel reported a network/panic error"
      break
    fi
    # No rkos-net glue: give the driver selftest a grace period, then SKIP.
    if [ "$GLUE_PRESENT" = 0 ] && [ -n "$BOOT_SEEN_AT" ]; then
      if [ $(( $(date +%s) - BOOT_SEEN_AT )) -ge 12 ]; then
        if [ "$DRIVER_OK" = 1 ]; then
          skip "kernel lacks the rkos-net glue (net-selftest only runs the virtio-net ARP test); virtio-net ARP reply from 10.0.2.2 was observed"
        else
          skip "kernel lacks the rkos-net glue; the net-selftest feature is present but empty (no virtio-net bring-up)"
        fi
        break
      fi
    fi
    sleep 0.2
  done

  if [ -z "$RESULT" ] && [ "$TCP_READY" = 0 ]; then
    if [ "$PING_OK" = 1 ]; then
      fail "ping works but the TCP echo listener never became ready"
    elif [ "$GLUE_PRESENT" = 1 ]; then
      fail "net-selftest is built in but no 'net: ping' line appeared within ${TIMEOUT}s"
    else
      skip "no rkos-net test output (kernel glue missing)"
    fi
  fi

  # Host-side TCP echo check.
  if [ -z "$RESULT" ] && [ "$TCP_READY" = 1 ]; then
    say "guest TCP listener ready, connecting from the host"
    if python3 - "$PORT" > "$OUTDIR/tcp-echo.log" 2>&1 <<'PY'
import socket, sys, time

port = int(sys.argv[1])
deadline = time.time() + 10
sock = None
while time.time() < deadline:
    try:
        sock = socket.create_connection(("127.0.0.1", port), timeout=2)
        break
    except OSError as error:
        last = error
        time.sleep(0.2)
if sock is None:
    sys.exit(f"connect failed: {last}")
payload = b"rkos-net-test\n"
sock.sendall(payload)
sock.settimeout(5)
data = b""
try:
    while len(data) < len(payload):
        chunk = sock.recv(4096)
        if not chunk:
            break
        data += chunk
finally:
    sock.close()
print(f"echo: {data!r}")
if payload.strip() not in data:
    sys.exit(f"bad echo: {data!r}")
PY
    then
      TCP_OK=1
      cat "$OUTDIR/tcp-echo.log" | sed 's/^/  /'
    else
      fail "TCP echo from the guest failed (see $OUTDIR/tcp-echo.log)"
    fi
  fi
fi

# ---------------------------------------------------------------------------
# 5. Report.
# ---------------------------------------------------------------------------
cleanup
trap - EXIT
[ -n "$RESULT" ] || {
  if [ "$PING_OK" = 1 ] && [ "$TCP_OK" = 1 ]; then
    RESULT=PASS
    REASON="ICMP ping 10.0.2.2 and TCP echo on port $PORT succeeded"
  else
    RESULT=FAIL
    REASON="network test incomplete (ping=$PING_OK tcp=$TCP_OK)"
  fi
}

TEXT_LOG="$OUTDIR/serial.txt"
tr -d '\r' < "$LOG" > "$TEXT_LOG" 2>/dev/null || true

{
  echo "# rkos net-test summary"
  echo "result=$RESULT"
  echo "reason=$REASON"
  echo "timestamp=$(date -Is)"
  echo "timeout_s=$TIMEOUT"
  echo "port=$PORT"
  echo "log=$LOG"
  echo "esp=$ESP"
  echo "system_package=$OUTDIR/system.rkos"
  echo "rkos_net_glue=$GLUE_PRESENT"
  echo "virtio_net_arp=$DRIVER_OK"
  echo "ping_ok=$PING_OK"
  echo "ping_line=${PING_LINE:-n/a}"
  echo "tcp_ready=$TCP_READY"
  echo "tcp_echo=$TCP_OK"
  echo "kernel=$(sha256sum "$KERNEL" 2>/dev/null | cut -d' ' -f1)"
} > "$SUMMARY"

echo "----- serial log tail -----"
grep -aE "net:|virtio-net:|rkos kernel: boot OK|panic|EXCEPTION" "$TEXT_LOG" 2>/dev/null | tail -25 || true
echo "----------------------------"
echo "summary: $SUMMARY"
case "$RESULT" in
  PASS) echo "PASS: $REASON"; exit 0 ;;
  SKIP) echo "SKIP: $REASON"; exit 0 ;;
  *)    echo "FAIL: $REASON" >&2; exit 1 ;;
esac
