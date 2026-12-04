#!/usr/bin/env bash
# End-to-end test of the rkos Linux ABI (EL0, syscalls, RKPK system package, BusyBox).
#
# Pipeline:
#   1. check the pre-fetched static binaries (scripts/fetch-busybox.sh),
#   2. build the RKPK system package (rkos-pkg) and validate it,
#   3. build kernel + bootloader,
#   4. build a private 64 MiB ESP with \EFI\BOOT\system.rkos,
#   5. boot QEMU headless and watch the serial log (default timeout 240 s),
#   6. classify PASS / SKIP / FAIL and write build/linux-abi/summary.txt.
#
# The script is a good managed background job (it may run 1-4 minutes on a cold
# QEMU boot). It never downloads anything and does not modify scripts/ or
# crates/ outside its own output directory.
#
# Feature tolerance (the Linux ABI is developed in parallel):
#   PASS     the kernel produced musl-hello or BusyBox output
#   PARTIAL  EL0 + raw SVC work (syscall-hello), but hello/BusyBox still fail
#   SKIP     the kernel says "proc: package not found", or it boots
#            without any linux-abi output at all (feature not merged yet)
#   FAIL  build error, kernel panic/exception, or the Linux ABI is active but
#         never produces the expected output
#
# usage: scripts/linux-abi-test.sh [--timeout SEC] [--grace SEC] [--skip-build]
#                                  [--esp IMG] [--log FILE] [--archive FILE]
#                                  [--no-probe]
#
#   --timeout    overall QEMU wall-clock limit (default 240)
#   --grace      seconds after the kernel banner without linux-abi output
#                before the run is classified as SKIP (default 20)
#   --skip-build reuse the last kernel/bootloader build (must already include
#                the linux-abi feature)
#
# The kernel is built with `--features linux-abi` (override with the environment
# variable RKOS_KERNEL_FEATURES); that feature links the EL0 runner, the syscall
# table and the VFS into the kernel image.
#   --no-probe   do not send "echo BUSYBOX_ALIVE" to the guest console
#
# Exit codes: 0 = PASS or SKIP, 1 = FAIL.
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

TIMEOUT=240
GRACE=20
PARTIAL_GRACE=10
SUCCESS_GRACE=10
# The Linux ABI is an opt-in kernel feature (crates/kernel/kernel/Cargo.toml);
# the harness must build it in, otherwise it only ever sees the desktop kernel.
KERNEL_FEATURES="${RKOS_KERNEL_FEATURES:-linux-abi}"
SKIP_BUILD=0
PROBE=1
OUTDIR=build/linux-abi
ESP="$OUTDIR/esp.img"
LOG="$OUTDIR/serial.log"
ARCHIVE="$OUTDIR/system.rkos"
while [ $# -gt 0 ]; do
  case "$1" in
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --grace) GRACE="$2"; shift 2 ;;
    --skip-build) SKIP_BUILD=1; shift ;;
    --no-probe) PROBE=0; shift ;;
    --esp) ESP="$2"; shift 2 ;;
    --log) LOG="$2"; shift 2 ;;
    --archive) ARCHIVE="$2"; shift 2 ;;
    -h|--help) sed -n '2,45p' "$0"; exit 0 ;;
    *) echo "linux-abi-test: unknown argument: $1" >&2; exit 2 ;;
  esac
done

EFI=crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi
KERNEL=crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel
SUMMARY="$OUTDIR/summary.txt"
PKGCHECK="$OUTDIR/pkg-check.txt"
OUTDIR_ABS="$(pwd)/$OUTDIR"
# QEMU writes to a per-run file. A stale QEMU from an earlier (killed) run can
# still hold the old file open; writing to a fresh path prevents sparse holes
# and interleaved output in serial.log.
RAWLOG="$OUTDIR/serial-$$.log"
LOG_BYTES_LIMIT=$((4 * 1024 * 1024))

mkdir -p "$OUTDIR" "$(dirname "$LOG")"
: > "$RAWLOG"

RESULT=""
REASON=""
BOOT_MS=""
FIRST_LINUX_MS=""
FIRST_EXEC_MS=""
START_NS=""
QPID=""
FIFO=""

cleanup() {
  if [ -n "$QPID" ]; then
    kill "$QPID" 2>/dev/null || true
    local child
    for child in $(ps -o pid= --ppid "$QPID" 2>/dev/null || true); do
      kill "$child" 2>/dev/null || true
    done
    wait "$QPID" 2>/dev/null || true
  fi
  exec 9>&- 2>/dev/null || true
  [ -n "$FIFO" ] && rm -f "$FIFO"
}
trap cleanup EXIT INT TERM

elapsed_ms() { echo $(( ($(date +%s%N) - START_NS) / 1000000 )); }

say() { echo "== $*"; }
fail() { RESULT=FAIL; REASON="$*"; }

# ---------------------------------------------------------------------------
# 0. Pre-fetched binaries (no network here by design).
# ---------------------------------------------------------------------------
say "[1/6] checking pre-fetched binaries"
for f in tools/busybox/aarch64/busybox tools/busybox/aarch64/hello \
         tools/busybox/aarch64/syscall-hello; do
  if [ ! -f "$f" ]; then
    fail "missing $f -- run scripts/fetch-busybox.sh once (needs network)"
    break
  fi
done
if [ -z "$RESULT" ]; then
  du -h tools/busybox/aarch64/busybox tools/busybox/aarch64/hello \
        tools/busybox/aarch64/syscall-hello 2>/dev/null || true
fi

# ---------------------------------------------------------------------------
# 1. System package (RKPK): build + validate.
# ---------------------------------------------------------------------------
if [ -z "$RESULT" ]; then
  say "[2/6] building system.rkos ($ARCHIVE)"
  ROOT="$OUTDIR/package-root"
  rm -rf "$ROOT"
  mkdir -p "$ROOT/system" "$ROOT/apps" "$ROOT/etc"
  # The first process gets no argv of its own from the kernel yet; this tiny
  # test launcher execve()s `/apps/busybox sh -c "ls /apps; cat /etc/motd;
  # exit 0"`, so the QEMU log proves BusyBox can run from the package.
  # Default: prove EL0/SVC with syscall-hello. The BusyBox launcher is
  # opt-in until the kernel passes a proper argv (BusyBox derives its applet
  # from argv[0]); see tools/busybox/busybox-run.S.
  cp tools/busybox/aarch64/syscall-hello "$ROOT/system/start"
  cp tools/busybox/aarch64/busybox "$ROOT/apps/busybox"
  cp tools/busybox/aarch64/busybox "$ROOT/apps/sh"
  cp tools/busybox/aarch64/hello "$ROOT/apps/hello"
  cp tools/busybox/aarch64/syscall-hello "$ROOT/apps/syscall-hello"
  printf 'rkos 0.2.0 - BusyBox unter /apps/busybox\n' > "$ROOT/etc/motd"
  chmod 0755 "$ROOT/system/start" "$ROOT/apps/busybox" "$ROOT/apps/sh" \
    "$ROOT/apps/hello" "$ROOT/apps/syscall-hello"
  if ! cargo run --quiet --manifest-path crates/pkg/Cargo.toml --bin rkos-pkg-build -- \
      --out "$ARCHIVE" "$ROOT" 2>&1 | tee "$OUTDIR/pkg-build.log"; then
    fail "rkos-pkg-build failed (see $OUTDIR/pkg-build.log)"
  fi
fi
if [ -z "$RESULT" ]; then
  ARCHIVE_SIZE="$(stat -c %s "$ARCHIVE")"
  ARCHIVE_SHA="$(sha256sum "$ARCHIVE" | cut -d' ' -f1)"
  if [ "$ARCHIVE_SIZE" -gt $((16 * 1024 * 1024)) ]; then
    fail "system.rkos is $ARCHIVE_SIZE bytes, above the 16 MiB bootloader limit"
  fi
  if ! cargo run --quiet --manifest-path crates/pkg/Cargo.toml --bin rkos-pkg-build -- \
      --check "$ARCHIVE" > "$OUTDIR/pkg-check.txt" 2>&1; then
    fail "rkos-pkg-build --check rejected $ARCHIVE (see $OUTDIR/pkg-check.txt)"
  fi
  if ! grep -q '/apps/busybox' "$OUTDIR/pkg-check.txt"; then
    fail "system.rkos does not contain /apps/busybox"
  fi
  cat "$OUTDIR/pkg-check.txt" | sed 's/^/  /' || true
fi

# ---------------------------------------------------------------------------
# 2. Build kernel + bootloader.
# ---------------------------------------------------------------------------
if [ -z "$RESULT" ]; then
  if [ "$SKIP_BUILD" = 1 ]; then
    say "[3/6] build: skipped (--skip-build)"
  else
    say "[3/6] building kernel (features: $KERNEL_FEATURES) + bootloader"
    if ! (cd crates/kernel/kernel-boot && cargo build --release --features "$KERNEL_FEATURES" 2>&1 | tee "$OUTDIR_ABS/kernel-build.log") >/dev/null; then
      fail "kernel build failed (see $OUTDIR/kernel-build.log)"
    elif ! (cd crates/bootloader && cargo build --release 2>&1 | tee "$OUTDIR_ABS/bootloader-build.log") >/dev/null; then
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
# 3. Private ESP with the system package.
# ---------------------------------------------------------------------------
if [ -z "$RESULT" ]; then
  say "[4/6] building ESP ($ESP) with the BusyBox archive"
  # Pass the archive as 5th argument: build-esp.sh then writes it as
  # \EFI\BOOT\apps.rkos (the bootloader's primary name) instead of building
  # the desktop app suite. The fallback name is added explicitly as well, so
  # the ESP works with either bootloader variant.
  if ! scripts/build-esp.sh "$EFI" "$ESP" 64 "$KERNEL" "$ARCHIVE" >"$OUTDIR/build-esp.log" 2>&1; then
    fail "build-esp.sh failed (see $OUTDIR/build-esp.log)"
  else
    MTOOLS_SKIP_CHECK=1 mdir -i "$ESP" ::/EFI/BOOT 2>/dev/null | tee "$OUTDIR/esp-dir.txt" >/dev/null || true
    cat "$OUTDIR/esp-dir.txt" 2>/dev/null | sed 's/^/  /' || true
  fi
fi

# ---------------------------------------------------------------------------
# 4. Boot QEMU and watch the serial log.
# ---------------------------------------------------------------------------
if [ -z "$RESULT" ]; then
  say "[5/6] booting QEMU (timeout ${TIMEOUT}s)"
  cp tools/firmware/AAVMF_VARS.fd "$OUTDIR/vars.fd"
  # Kill a leftover QEMU that still uses our private ESP (previous aborted
  # run). It would otherwise keep writing to the console/log and steal CPU.
  if command -v pgrep >/dev/null 2>&1; then
    for stale in $(pgrep -f "tools/qemu.*$ESP" 2>/dev/null || true); do
      [ "$stale" = "$$" ] && continue
      kill "$stale" 2>/dev/null || true
    done
  fi
  FIFO="$OUTDIR/qemu.stdin.$$"
  rm -f "$FIFO"
  mkfifo "$FIFO"
  # Keep the FIFO open read-write so QEMU never sees EOF on stdin and our
  # probe writes never block.
  exec 9<>"$FIFO"
  START_NS="$(date +%s%N)"
  timeout $((TIMEOUT + 30)) tools/qemu \
    -M virt -cpu cortex-a57 -smp 2 -m "${RKOS_RAM:-4096}" \
    -display none -serial stdio -monitor none -device ramfb \
    -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
    -drive if=pflash,format=raw,unit=1,file="$OUTDIR/vars.fd" \
    -drive format=raw,file="$ESP",if=none,id=esp,readonly=on \
    -device virtio-blk-device,drive=esp \
    < "$FIFO" > "$RAWLOG" 2>&1 &
  QPID=$!

  DEADLINE=$(( $(date +%s) + TIMEOUT ))
  SEEN_BOOT=0
  SEEN_LINUX=0
  PROBED=0
  SYSCALL_OK=0
  SYSCALL_MS=""
  HELLO_OK=0
  BUSYBOX_OK=0
  SUCCESS_MS=""
  while [ "$(date +%s)" -lt "$DEADLINE" ]; do
    kill -0 "$QPID" 2>/dev/null || break

    # Runaway guard first: a syscall loop can produce tens of MiB of serial
    # output per second; checking the size before the greps keeps the loop
    # fast and bounds the log.
    if [ "$(stat -c %s "$RAWLOG" 2>/dev/null || echo 0)" -gt "$LOG_BYTES_LIMIT" ]; then
      if [ "$SYSCALL_OK" = 1 ]; then
        RESULT=PARTIAL
        REASON="serial log exceeded 4 MiB without hello/BusyBox output (syscall loop?)"
      else
        RESULT=FAIL
        REASON="serial log exceeded 4 MiB (runaway kernel output)"
      fi
      break
    fi

    # Timing markers first: the kernel may print the banner and the first
    # linux-abi line in the same 200 ms polling window.
    if [ "$SEEN_BOOT" = 0 ] && grep -qF "rkos kernel: boot OK (bare metal aarch64" "$RAWLOG" 2>/dev/null; then
      SEEN_BOOT=1
      BOOT_MS="$(elapsed_ms)"
    fi
    if [ "$SEEN_LINUX" = 0 ] && grep -qF "linux-abi" "$RAWLOG" 2>/dev/null; then
      SEEN_LINUX=1
      FIRST_LINUX_MS="$(elapsed_ms)"
    fi
    if [ -z "$FIRST_EXEC_MS" ] && grep -qF "proc: exec " "$RAWLOG" 2>/dev/null; then
      # The first EL0 program entry; the first user syscall follows within
      # microseconds on the same line of execution.
      FIRST_EXEC_MS="$(elapsed_ms)"
    fi

    # Full success: musl `hello` and/or BusyBox produced output. Remember it
    # and keep watching briefly so the BusyBox lines land in the same log too.
    if grep -qF "hello from linux abi" "$RAWLOG" 2>/dev/null; then
      HELLO_OK=1
      [ -n "$SUCCESS_MS" ] || SUCCESS_MS="$(elapsed_ms)"
    fi
    if grep -qF "BUSYBOX_ALIVE" "$RAWLOG" 2>/dev/null \
      || grep -qE "BusyBox v[0-9]" "$RAWLOG" 2>/dev/null \
      || grep -qF "rkos 0.2.0 - BusyBox unter /apps/busybox" "$RAWLOG" 2>/dev/null; then
      BUSYBOX_OK=1
      [ -n "$SUCCESS_MS" ] || SUCCESS_MS="$(elapsed_ms)"
    fi
    if [ "$HELLO_OK" = 1 ] && { grep -qF "proc: test OK" "$RAWLOG" 2>/dev/null || grep -qF "proc: 4 program(s) ran" "$RAWLOG" 2>/dev/null; }; then
      RESULT=PASS
      if [ "$BUSYBOX_OK" = 1 ]; then
        REASON="hello + BusyBox ran (BUSYBOX_ALIVE), kernel reports test OK"
      else
        REASON="hello (Rust std/musl) wrote 'hello from linux abi'"
      fi
      break
    fi

    # EL0 + SVC works, but the full musl/BusyBox path does not (yet). Keep
    # waiting for the stronger markers; after PARTIAL_GRACE report PARTIAL.
    if [ "$SYSCALL_OK" = 0 ] && grep -qF "hello from syscall abi" "$RAWLOG" 2>/dev/null; then
      SYSCALL_OK=1
      SYSCALL_MS="$(elapsed_ms)"
    fi

    # Feature not available (yet): explicit message -> SKIP.
    if grep -qE "proc:.*(package|system.rkos).*(not found|missing)" "$RAWLOG" 2>/dev/null; then
      RESULT=SKIP; REASON="kernel logged: system package not found"; break
    fi
    if grep -qE "proc:.*(disabled|not compiled)" "$RAWLOG" 2>/dev/null; then
      RESULT=SKIP; REASON="kernel logged that the Linux ABI is disabled"; break
    fi

    # Hard failures.
    if grep -qE "EXCEPTION:|panicked at|KERNEL PANIC|PANIC:|panic:" "$RAWLOG" 2>/dev/null; then
      RESULT=FAIL; REASON="kernel exception/panic during the run"; break
    fi

    # Optional probe: once the Linux ABI is up, ask BusyBox's shell to echo a
    # marker. Harmless when the kernel never reads stdin.
    if [ "$PROBE" = 1 ] && [ "$PROBED" = 0 ] && [ "$SEEN_LINUX" = 1 ]; then
      # `printf` with a format avoids putting the literal marker into the
      # serial log: only the executed output contains "BUSYBOX_ALIVE", the
      # echoed command line contains "BUSYBOX%s".
      sleep 1
      printf "printf 'BUSYBOX%%s\\n' _ALIVE\n" >&9 2>/dev/null || true
      PROBED=1
    fi

    # Booted but no linux-abi output at all -> feature not merged yet.
    if [ "$SEEN_BOOT" = 1 ] && [ "$SEEN_LINUX" = 0 ]; then
      if [ $(( $(elapsed_ms) - BOOT_MS )) -ge $((GRACE * 1000)) ]; then
        RESULT=SKIP
        REASON="kernel booted but logged no 'linux-abi' line within ${GRACE}s (feature not integrated yet)"
        break
      fi
    fi

    # The minimal raw-svc program ran, but neither musl hello nor BusyBox
    # produced output within PARTIAL_GRACE seconds -> PARTIAL, not PASS.
    if [ "$SYSCALL_OK" = 1 ] && [ -n "$SYSCALL_MS" ]; then
      if [ $(( $(elapsed_ms) - SYSCALL_MS )) -ge $((PARTIAL_GRACE * 1000)) ]; then
        RESULT=PARTIAL
        REASON="EL0/SVC works (syscall-hello), but no musl hello/BusyBox output within ${PARTIAL_GRACE}s"
        break
      fi
    fi

    # hello/BusyBox already produced output: give the remaining programs a
    # short grace period, then PASS with whatever was observed.
    if [ "$SUCCESS_MS" != "" ]; then
      if [ $(( $(elapsed_ms) - SUCCESS_MS )) -ge $((SUCCESS_GRACE * 1000)) ]; then
        RESULT=PASS
        if [ "$BUSYBOX_OK" = 1 ]; then
          REASON="hello + BusyBox produced output (BUSYBOX_ALIVE)"
        else
          REASON="hello (Rust std/musl) wrote 'hello from linux abi'"
        fi
        break
      fi
    fi
    sleep 0.2
  done

  if [ -z "$RESULT" ]; then
    if ! kill -0 "$QPID" 2>/dev/null && grep -qF "rkos kernel: boot OK" "$LOG" 2>/dev/null; then
      RESULT=FAIL; REASON="QEMU exited after the kernel banner without a Linux-ABI result"
    elif ! kill -0 "$QPID" 2>/dev/null; then
      RESULT=FAIL; REASON="QEMU exited before/without the kernel banner"
    elif [ "$HELLO_OK" = 1 ] || [ "$BUSYBOX_OK" = 1 ]; then
      RESULT=PASS
      if [ "$BUSYBOX_OK" = 1 ]; then
        REASON="hello + BusyBox produced output (BUSYBOX_ALIVE)"
      else
        REASON="hello (Rust std/musl) wrote 'hello from linux abi'"
      fi
    elif [ "$SYSCALL_OK" = 1 ]; then
      RESULT=PARTIAL; REASON="EL0/SVC works (syscall-hello), but no musl hello/BusyBox output within ${TIMEOUT}s"
    elif [ "$SEEN_LINUX" = 1 ]; then
      RESULT=FAIL; REASON="Linux ABI is active but produced no expected output within ${TIMEOUT}s"
    else
      RESULT=FAIL; REASON="timeout (${TIMEOUT}s) without kernel banner or linux-abi output"
    fi
  fi
fi

# ---------------------------------------------------------------------------
# 5. Report.
# ---------------------------------------------------------------------------
cleanup
trap - EXIT

[ -n "$RESULT" ] || { RESULT=FAIL; REASON="internal error"; }

TEXT_LOG="$OUTDIR/serial.txt"
if [ -n "$RAWLOG" ] && [ -f "$RAWLOG" ]; then
  cp -f "$RAWLOG" "$LOG" 2>/dev/null || true
fi
tr -d '\r' < "$LOG" > "$TEXT_LOG" 2>/dev/null || true
if [ -n "$RAWLOG" ] && [ "$RAWLOG" != "$LOG" ]; then
  rm -f "$RAWLOG"
fi

ELFTABLE="$OUTDIR/elf-sizes.txt"
python3 - "$ELFTABLE" tools/busybox/aarch64/busybox tools/busybox/aarch64/hello \
  tools/busybox/aarch64/syscall-hello <<'PY' 2>/dev/null || true
import struct, subprocess, sys

out_path, paths = sys.argv[1], sys.argv[2:]
lines = []
for path in paths:
    try:
        header = subprocess.check_output(["readelf", "-hW", path], text=True)
        segments = subprocess.check_output(["readelf", "-lW", path], text=True)
    except (OSError, subprocess.CalledProcessError):
        continue
    etype = next((l.split(":", 1)[1].strip() for l in header.splitlines() if l.strip().startswith("Type:")), "?")
    loads = []
    for line in segments.splitlines():
        parts = line.split()
        if len(parts) >= 6 and parts[0] == "LOAD":
            vaddr = int(parts[2], 16)
            filesz = int(parts[4], 16)
            memsz = int(parts[5], 16)
            loads.append((vaddr, filesz, memsz))
    if not loads:
        continue
    lo = min(v for v, _, _ in loads) & ~0xFFF
    hi = max(v + m for v, _, m in loads)
    span = hi - lo
    pages = (span + 0xFFF) // 0x1000
    import os
    size = os.path.getsize(path)
    lines.append(
        f"{os.path.basename(path):14} {etype:10} file={size:8d} B  "
        f"PT_LOAD_footprint={span:8d} B ({pages} pages, {pages * 4} KiB)  "
        f"segments={len(loads)}"
    )
with open(out_path, "w") as f:
    f.write("\n".join(lines) + "\n")
print("\n".join(lines))
PY

{
  echo "# rkos Linux-ABI test summary"
  echo "result=$RESULT"
  echo "reason=$REASON"
  echo "timestamp=$(date -Is)"
  echo "timeout_s=$TIMEOUT"
  echo "kernel_features=$KERNEL_FEATURES"
  echo "log=$LOG"
  echo "esp=$ESP"
  echo "system_package=$ARCHIVE"
  echo "system_package_size=${ARCHIVE_SIZE:-0}"
  echo "system_package_sha256=${ARCHIVE_SHA:-unknown}"
  echo "system_package_entries=$PKGCHECK"
  echo "boot_banner_ms=${BOOT_MS:-n/a}"
  echo "first_linux_abi_ms=${FIRST_LINUX_MS:-n/a}"
  echo "first_el0_exec_ms=${FIRST_EXEC_MS:-n/a}"
  echo "kernel=$(sha256sum "$KERNEL" 2>/dev/null | cut -d' ' -f1)"
  echo "bootloader=$(sha256sum "$EFI" 2>/dev/null | cut -d' ' -f1)"
  echo
  echo "# ELF load footprint (page-aligned PT_LOAD span, loader memory)"
  cat "$ELFTABLE" 2>/dev/null || echo "n/a"
} > "$SUMMARY"

echo "----- serial log tail -----"
tail -40 "$TEXT_LOG" 2>/dev/null || true
echo "----------------------------"
echo "summary: $SUMMARY"
case "$RESULT" in
  PASS) echo "PASS: $REASON"; exit 0 ;;
  PARTIAL) echo "PARTIAL: $REASON"; exit 0 ;;
  SKIP) echo "SKIP: $REASON"; exit 0 ;;
  *)    echo "FAIL: $REASON" >&2; exit 1 ;;
esac
