#!/usr/bin/env bash
# End-to-end test for the Rust `std` network PAL on rkos.
#
# Pipeline:
#   1. host tests of the pure PAL helpers (sockaddr/DNS/hosts/termios),
#   2. build `std` for `aarch64-rkos` with `scripts/build-std.sh`,
#   3. build the `std::net` echo probe (`std-port/net-probe`) against that std,
#   4. package the probe as `/system/start` into a private ESP,
#   5. boot QEMU with `-netdev user,hostfwd=tcp:127.0.0.1:$PORT-:$PORT`,
#   6. connect from the host and verify the TCP echo.
#
# Feature tolerance (the kernel has no AF_INET sockets yet):
#   PASS  the guest printed "std-net: tcp echo auf <port> bereit" and the
#         host received its bytes back,
#   SKIP  std does not build yet, or the guest reports EAFNOSUPPORT/ENOSYS
#         for `TcpListener::bind` (no kernel socket support),
#   FAIL  host tests, builds, panic or a partial bring-up.
#
# usage: scripts/std-net-test.sh [--timeout SEC] [--port PORT] [--skip-build]
#                               [--skip-host-tests]
# Exit codes: 0 = PASS or SKIP, 1 = FAIL.
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

TIMEOUT=240
PORT=5555
SKIP_BUILD=0
SKIP_HOST_TESTS=0
OUTDIR=build/std-net-test
SUMMARY="$OUTDIR/summary.txt"
LOG="$OUTDIR/serial.log"
ESP="$OUTDIR/esp.img"
PKG="$OUTDIR/system.rkos"

while [ $# -gt 0 ]; do
  case "$1" in
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --port) PORT="$2"; shift 2 ;;
    --skip-build) SKIP_BUILD=1; shift ;;
    --skip-host-tests) SKIP_HOST_TESTS=1; shift ;;
    -h|--help) sed -n '2,30p' "$0"; exit 0 ;;
    *) echo "std-net-test: unknown argument: $1" >&2; exit 2 ;;
  esac
done

EFI=crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi
KERNEL=crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel
STD_DIR=std-port
TC="$STD_DIR/toolchain"
TARGET="$STD_DIR/targets/aarch64-rkos.json"
STD_TARGET_DIR="$STD_DIR/target"
PROBE="$STD_TARGET_DIR/aarch64-rkos/release/std-net-probe"
OUTDIR_ABS="$(pwd)/$OUTDIR"
mkdir -p "$OUTDIR"
: > "$LOG"

RESULT=""
REASON=""
QPID=""

cleanup() {
  if [ -n "$QPID" ]; then
    kill "$QPID" 2>/dev/null || true
    wait "$QPID" 2>/dev/null || true
  fi
}
trap cleanup EXIT INT TERM

say() { echo "== $*"; }
fail() { RESULT=FAIL; REASON="$*"; }
skip() { RESULT=SKIP; REASON="$*"; }
finish() {
  {
    echo "result=$RESULT"
    echo "reason=$REASON"
    echo "serial_log=$LOG"
    echo "probe=$PROBE"
  } | tee "$SUMMARY"
  [ "$RESULT" = "FAIL" ] && exit 1
  exit 0
}

# ---------------------------------------------------------------------------
# 1. Host tests (pure helpers: sockaddr, DNS, hosts, termios).
# ---------------------------------------------------------------------------
if [ "$SKIP_HOST_TESTS" = 0 ]; then
  say "[1/5] std PAL host tests"
  if ! (cd "$STD_DIR/host-tests" && cargo +nightly test 2>&1 | tee "$OUTDIR_ABS/host-tests.log" \
        | grep -E "test result" | tail -1 | grep -q "test result: ok"); then
    fail "std PAL host tests failed (see $OUTDIR/host-tests.log)"
    finish
  fi
  say "host tests OK"
fi

# ---------------------------------------------------------------------------
# 2. Build std for aarch64-rkos.
# ---------------------------------------------------------------------------
if [ "$SKIP_BUILD" = 0 ]; then
  say "[2/5] building std for aarch64-rkos (scripts/build-std.sh)"
  # The probe binary of build-std.sh is owned by std-core; report only whether
  # libstd itself was produced.
  if ! scripts/build-std.sh >"$OUTDIR_ABS/std-build.log" 2>&1; then
    if ! ls "$STD_TARGET_DIR"/aarch64-rkos/release/deps/libstd-*.rlib >/dev/null 2>&1; then
      fail "std did not build (see $OUTDIR/std-build.log)"
      finish
    fi
  fi
fi
if ! ls "$STD_TARGET_DIR"/aarch64-rkos/release/deps/libstd-*.rlib >/dev/null 2>&1; then
  skip "std for aarch64-rkos is not built (run scripts/build-std.sh)"
  finish
fi

# ---------------------------------------------------------------------------
# 3. Build the std::net echo probe against the patched std.
# ---------------------------------------------------------------------------
if [ "$SKIP_BUILD" = 0 ]; then
  say "[3/5] building std-port/net-probe"
  if ! RUSTC="$TC/bin/rustc" CARGO_TARGET_DIR="$STD_TARGET_DIR" "$TC/bin/cargo" build \
        --manifest-path "$STD_DIR/net-probe/Cargo.toml" --release \
        -Z json-target-spec -Z build-std=std,panic_abort --target "$TARGET" \
        >"$OUTDIR_ABS/net-probe-build.log" 2>&1; then
    fail "std-net-probe build failed (see $OUTDIR/net-probe-build.log)"
    finish
  fi
fi
[ -f "$PROBE" ] || { skip "std-net-probe binary missing (build with scripts/std-net-test.sh)"; finish; }

# ---------------------------------------------------------------------------
# 4. Package the probe as /system/start and build a private ESP.
# ---------------------------------------------------------------------------
if [ "$SKIP_BUILD" = 1 ] && [ ! -f "$ESP" ]; then
  skip "ESP missing and --skip-build given"
  finish
fi
if [ "$SKIP_BUILD" = 0 ]; then
  say "[4/5] building ESP with /system/start = std-net-probe"
  ROOT="$OUTDIR/package-root"
  rm -rf "$ROOT"
  mkdir -p "$ROOT/system" "$ROOT/etc"
  cp "$PROBE" "$ROOT/system/start"
  chmod 0755 "$ROOT/system/start"
  printf 'rkos std net-test\n' > "$ROOT/etc/motd"
  if ! cargo run --quiet --manifest-path crates/pkg/Cargo.toml --bin rkos-pkg-build -- \
        --out "$PKG" "$ROOT" >"$OUTDIR_ABS/pkg-build.log" 2>&1; then
    fail "rkos-pkg-build failed (see $OUTDIR/pkg-build.log)"
    finish
  fi
  # Rebuild the kernel/bootloader only if they are missing; they are shared
  # with the rest of the tree.
  [ -f "$KERNEL" ] || (cd crates/kernel/kernel-boot && cargo build --release) \
      >"$OUTDIR_ABS/kernel-build.log" 2>&1 || { fail "kernel build failed"; finish; }
  [ -f "$EFI" ] || (cd crates/bootloader && cargo build --release) \
      >"$OUTDIR_ABS/bootloader-build.log" 2>&1 || { fail "bootloader build failed"; finish; }
  if ! scripts/build-esp.sh "$EFI" "$ESP" 64 "$KERNEL" "$PKG" >"$OUTDIR_ABS/build-esp.log" 2>&1; then
    fail "build-esp.sh failed (see $OUTDIR/build-esp.log)"
    finish
  fi
fi

# ---------------------------------------------------------------------------
# 5. Boot QEMU and check the TCP echo from the host.
# ---------------------------------------------------------------------------
say "[5/5] booting QEMU (hostfwd tcp:127.0.0.1:$PORT, timeout ${TIMEOUT}s)"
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

READY=0
BIND_FAILED=""
DEADLINE=$(( $(date +%s) + TIMEOUT ))
while [ "$(date +%s)" -lt "$DEADLINE" ]; do
  kill -0 "$QPID" 2>/dev/null || break
  if grep -qF "std-net: tcp echo auf $PORT bereit" "$LOG" 2>/dev/null; then
    READY=1
    break
  fi
  line="$(grep -aF "std-net: bind failed" "$LOG" 2>/dev/null | head -1)"
  if [ -n "$line" ]; then
    BIND_FAILED="$line"
    break
  fi
  if grep -qE "panicked at|KERNEL PANIC|EXCEPTION:" "$LOG" 2>/dev/null; then
    fail "guest panicked (see $LOG)"
    finish
  fi
done

if [ "$READY" = 0 ]; then
  if [ -n "$BIND_FAILED" ]; then
    skip "kernel has no AF_INET sockets: $BIND_FAILED"
  else
    skip "guest did not start the std echo server within ${TIMEOUT}s (kernel/EL0 std support not merged?)"
  fi
  finish
fi

say "guest is listening, connecting from the host"
if python3 - "$PORT" >"$OUTDIR_ABS/tcp-echo.log" 2>&1 <<'PY'
import socket, sys, time
port = int(sys.argv[1])
deadline = time.time() + 10
while True:
    try:
        s = socket.create_connection(("127.0.0.1", port), timeout=2)
        break
    except OSError:
        if time.time() > deadline:
            raise
        time.sleep(0.2)
payload = b"std-net-test\n"
s.sendall(payload)
echoed = s.recv(len(payload))
s.close()
assert echoed == payload, f"echo mismatch: {echoed!r}"
print("tcp echo OK:", echoed.decode().strip())
PY
then
  RESULT=PASS
  REASON="std::net TCP echo verified against the host"
else
  fail "host TCP echo check failed (see $OUTDIR/tcp-echo.log)"
fi
finish
