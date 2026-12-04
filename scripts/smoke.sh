#!/usr/bin/env bash
# Overall smoke test for the rkos tree.
#
# Default (fast, roughly 10-30 s): host unit/integration tests for every
# component crate, release builds for the platform crates, the app ELF +
# initramfs build, and the bootloader + kernel build. No emulator is started.
#
# --full (slow, several minutes): additionally boots QEMU for the kernel
# bring-up, the UEFI handover/fbcon path, the framebuffer terminal, the
# desktop (terminal window + virtio mouse) and the Linux ABI end-to-end test.
# It also verifies that the opt-in `linux-abi` kernel feature does not change
# the normal boot when no initramfs is supplied.
#
# usage: scripts/smoke.sh [--full] [--verbose] [--timeout SEC]
#
#   --full        include the QEMU end-to-end tests
#   --verbose     print the captured log of successful checks too
#   --timeout N   per-check timeout in seconds (default 240; QEMU checks get 2N)
#
# Output: one PASS/FAIL/SKIP line per check, a compact summary and an exit
# code (0 = no FAIL, 1 = at least one FAIL). Per-check logs live in
# build/smoke/. A skipped check (missing optional crate/feature) is not a
# failure.
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

FULL=0
VERBOSE=0
CHECK_TIMEOUT=240
while [ $# -gt 0 ]; do
  case "$1" in
    --full) FULL=1; shift ;;
    --verbose|-v) VERBOSE=1; shift ;;
    --timeout) CHECK_TIMEOUT="$2"; shift 2 ;;
    -h|--help) sed -n '2,23p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "smoke: unknown argument: $1" >&2; exit 2 ;;
  esac
done

LOGDIR=build/smoke
rm -rf "$LOGDIR"
mkdir -p "$LOGDIR"
START=$(date +%s)
PASS=0
FAIL=0
SKIP=0
FAILED=()
IDX=0

slug() {
  echo "$1" | tr '[:upper:]' '[:lower:]' | tr -cs 'a-z0-9' '-' | sed 's/^-//; s/-$//'
}

_run() {
  local name="$1" tmo="$2"
  shift 2
  IDX=$((IDX + 1))
  local log
  log=$(printf '%s/%02d-%s.log' "$LOGDIR" "$IDX" "$(slug "$name")")
  local t0 rc=0 dt
  t0=$(date +%s)
  timeout "$tmo" "$@" >"$log" 2>&1 || rc=$?
  dt=$(( $(date +%s) - t0 ))
  if [ "$rc" -eq 0 ]; then
    PASS=$((PASS + 1))
    printf 'PASS  %-48s %3ss\n' "$name" "$dt"
    if [ "$VERBOSE" -eq 1 ]; then
      sed 's/^/      /' "$log"
    fi
  else
    FAIL=$((FAIL + 1))
    FAILED+=("$name")
    printf 'FAIL  %-48s %3ss  exit %s\n' "$name" "$dt" "$rc"
    printf '      log: %s\n' "$log"
    tail -n 8 "$log" | sed 's/^/      /'
  fi
}

check() { _run "$1" "$CHECK_TIMEOUT" "${@:2}"; }
check_long() { _run "$1" $((CHECK_TIMEOUT * 2)) "${@:2}"; }

skip() {
  SKIP=$((SKIP + 1))
  printf 'SKIP  %-48s     %s\n' "$1" "$2"
}

host_test() { # name crate-dir [target]
  local name="$1" dir="$2" target="${3:-}"
  if [ -n "$target" ]; then
    check "$name" bash -c "cd '$dir' && cargo test --quiet --target $target"
  else
    check "$name" bash -c "cd '$dir' && cargo test --quiet"
  fi
}

build_crate() { # name crate-dir
  local name="$1" dir="$2"
  check "$name" bash -c "cd '$dir' && cargo build --release --quiet"
}

# True when all given TCP ports can be bound on 127.0.0.1.
ports_free() {
  python3 - "$@" <<'PY'
import socket
import sys

for port in map(int, sys.argv[1:]):
    sock = socket.socket()
    try:
        sock.bind(("127.0.0.1", port))
    except OSError:
        sys.exit(1)
    finally:
        sock.close()
PY
}

# Wait up to $1 * 0.5 s for all following ports to become free.
wait_ports_free() {
  local tries="$1"
  shift
  local i=0
  while [ "$i" -lt "$tries" ]; do
    if ports_free "$@"; then
      return 0
    fi
    sleep 0.5
    i=$((i + 1))
  done
  return 1
}

# ---------------------------------------------------------------------------
# Feature guard for the opt-in Linux ABI.
#
# Requirement: with the feature compiled in, the Linux ABI may only take over
# when the initramfs actually contains /bin/busybox or /init; without one the
# normal desktop/fbcon boot must stay reachable. The feature-off default is
# checked by the normal QEMU tests above.
# ---------------------------------------------------------------------------
linux_abi_guard() {
  local manifest=crates/kernel/kernel-boot/Cargo.toml
  if ! grep -qE '^[[:space:]]*linux-abi[[:space:]]*=' "$manifest"; then
    skip "guard: linux-abi feature off/on" "kernel feature linux-abi not merged yet"
    return
  fi

  # Feature off: build a private default kernel (so a concurrent feature
  # build cannot leak into this check), boot the normal frontend and reject
  # any Linux-ABI user-code output.
  check_long "guard: linux-abi off (default boot)" bash -c "
    set -e
    TARGET=\"\$(pwd)/build/smoke/kernel-default-target\"
    (cd crates/kernel/kernel-boot && CARGO_TARGET_DIR=\"\$TARGET\" cargo build --release --quiet)
    K=\"\$TARGET/aarch64-unknown-none/release/rkos-kernel\"
    scripts/qemu-kernel-test.sh --kernel \"\$K\" --expect 'rkos:/>' --timeout 60 \
      --log build/smoke/linux-abi-off.log
    ! grep -qE 'hello from linux abi|hello from syscall abi|BUSYBOX_ALIVE|proc: (exec|EL0)' \
      build/smoke/linux-abi-off.log
  "

  # Feature on but no initramfs: no user code may run. The normal frontend
  # should remain reachable (fallback), which is what keeps the default boot
  # behaviour unchanged for feature builds.
  check_long "guard: linux-abi on without initramfs" bash -c "
    set -e
    TARGET=\"\$(pwd)/build/smoke/linux-abi-feature-target\"
    (cd crates/kernel/kernel-boot && \
      CARGO_TARGET_DIR=\"\$TARGET\" cargo build --release --quiet --features linux-abi)
    K=\"\$TARGET/aarch64-unknown-none/release/rkos-kernel\"
    scripts/qemu-kernel-test.sh --kernel \"\$K\" --expect 'rkos:/>' --timeout 60 \
      --log build/smoke/linux-abi-noinit.log
    ! grep -qE 'hello from linux abi|hello from syscall abi|BUSYBOX_ALIVE|proc: (exec|EL0)' \
      build/smoke/linux-abi-noinit.log
  "
}

# ---------------------------------------------------------------------------
# Banner
# ---------------------------------------------------------------------------
if [ "$FULL" -eq 1 ]; then MODE=full; else MODE=default; fi
REV=$(git rev-parse --short HEAD 2>/dev/null || echo unknown)
echo "== rkos smoke test ($MODE) =="
echo "   repo: $(pwd)  rev: $REV  $(date '+%Y-%m-%d %H:%M')"
echo

# ---------------------------------------------------------------------------
# Layering rules (mandatory, see docs/ARCHITECTURE.md)
# ---------------------------------------------------------------------------
check "layering: kernel rules" scripts/check-layering.sh

# ---------------------------------------------------------------------------
# Host tests (fast, no emulator)
# ---------------------------------------------------------------------------
host_test "tests: rkos-terminal" crates/terminal
host_test "tests: rkos-gfx" crates/gfx
host_test "tests: rkos-de" crates/de
if [ -d crates/compositor ]; then
  host_test "tests: rkos-compositor" crates/compositor
else
  skip "tests: rkos-compositor" "crates/compositor not present yet"
fi
host_test "tests: rkos-linux-abi" crates/linux-abi x86_64-unknown-linux-gnu
host_test "tests: rkos-syscalls" crates/syscalls
host_test "tests: rkos-vfs" crates/vfs
host_test "tests: rkos-proc" crates/proc
host_test "tests: rkos-usermode" crates/usermode x86_64-unknown-linux-gnu
host_test "tests: rkos-modloader" crates/modloader
host_test "tests: rkos-initramfs" crates/initramfs
host_test "tests: rkos-log" crates/log
host_test "tests: rkos-app-abi" crates/app-abi
host_test "tests: rkos-surface-client" crates/surface-client
host_test "tests: rkos-app framework" crates/app-framework
check "tests: rkos-common" bash -c "cargo test -p rkos-common --quiet"

# ---------------------------------------------------------------------------
# Builds (fast)
# ---------------------------------------------------------------------------
build_crate "build: rkos-arch" crates/arch
build_crate "build: rkos-mm" crates/mm
build_crate "build: rkos-drivers" crates/drivers
check "build: app ELFs + apps.rkos" scripts/build-apps.sh
check "build: app runtime (apps/rt)" bash -c "cd crates/apps/rt && cargo build --release --quiet"
build_crate "build: bootloader (UEFI)" crates/bootloader
build_crate "build: kernel (default)" crates/kernel/kernel-boot

# ---------------------------------------------------------------------------
# QEMU end-to-end tests (slow, opt-in)
# ---------------------------------------------------------------------------
if [ "$FULL" -eq 1 ]; then
  echo
  check_long "qemu: kernel direct boot" bash -c "
    set -e
    TARGET=\"\$(pwd)/build/smoke/kernel-default-target\"
    (cd crates/kernel/kernel-boot && CARGO_TARGET_DIR=\"\$TARGET\" cargo build --release --quiet)
    K=\"\$TARGET/aarch64-unknown-none/release/rkos-kernel\"
    scripts/qemu-kernel-test.sh --kernel \"\$K\" --expect 'rkos:/>' --timeout 90
  "
  check_long "qemu: UEFI handover + fbcon" \
    scripts/handover-test.sh --timeout 300
  if wait_ports_free 20 5955 5755; then
    check_long "qemu: framebuffer terminal" \
      scripts/qemu-fb-test.sh --timeout 300
  else
    skip "qemu: framebuffer terminal" "VNC ports 5955/5755 busy (another test running)"
  fi
  if wait_ports_free 20 5909 5709; then
    check_long "qemu: desktop + terminal window + mouse" \
      scripts/qemu-mouse-test.sh --timeout 300
  else
    skip "qemu: desktop + terminal window + mouse" "VNC ports 5909/5709 busy (another test running)"
  fi
  # GOP path (UTM/real UEFI): the bundled QEMU/EDK2 has no virtio-gpu GOP, so
  # the smoke uses the same kernel GOP code over EDK2's ramfb GOP. The primary
  # virtio-gpu mode is `scripts/gop-test.sh` on a GOP-capable QEMU/UTM.
  check_long "qemu: GOP framebuffer + UART input" \
    scripts/gop-test.sh --ramfb-fallback --timeout 240
  linux_abi_guard
  # linux-abi-test builds the feature kernel into the default target. Use
  # private serial/ESP paths so a concurrently running agent test cannot
  # corrupt this check's artifacts (the summary dir is still shared).
  check_long "qemu: linux-abi end-to-end" \
    scripts/linux-abi-test.sh --timeout 300 \
      --esp build/smoke/linux-abi-esp.img \
      --log build/smoke/linux-abi-serial.log
  check "restore: default kernel build" \
    bash -c "cd crates/kernel/kernel-boot && cargo build --release --quiet"
else
  skip "qemu: kernel/handover/fbcon/mouse" "use --full"
  skip "guard: linux-abi feature off/on" "use --full"
fi

# ---------------------------------------------------------------------------
# Summary
# ---------------------------------------------------------------------------
TOTAL=$((PASS + FAIL + SKIP))
ELAPSED=$(( $(date +%s) - START ))
echo
if [ "$FAIL" -ne 0 ]; then
  printf '== summary: %d checks, %d PASS, %d FAIL, %d SKIP in %ss ==\n' \
    "$TOTAL" "$PASS" "$FAIL" "$SKIP" "$ELAPSED"
  printf 'FAILED: %s\n' "${FAILED[*]}"
  echo "SMOKE: FAIL"
  exit 1
fi
printf '== summary: %d checks, %d PASS, %d FAIL, %d SKIP in %ss ==\n' \
  "$TOTAL" "$PASS" "$FAIL" "$SKIP" "$ELAPSED"
echo "SMOKE: PASS"
exit 0
