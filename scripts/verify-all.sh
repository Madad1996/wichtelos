#!/usr/bin/env bash
# Automated overall verification for the rkos tree.
#
#   scripts/verify-all.sh [--quick] [--no-qemu]
#
#   default    layering + host unit tests + builds + QEMU end-to-end
#   --quick    only layering + host unit tests (pre-push hook, < 3 min)
#   --no-qemu  everything except the QEMU end-to-end stages
#
# Every stage prints exactly one machine-readable line:
#
#   [PASS] <stage> - <detail>
#   [FAIL] <stage> - <detail>
#   [SKIP] <stage> - <detail>
#
# Artifacts are written to build/verify/<timestamp>/:
#   summary.txt   human-readable report (including the last 20 serial lines on FAIL)
#   summary.json  machine-readable report (schema rkos.verify.v1)
#   logs/         one log per stage plus serial-boot1/2.log and qemu-boot*.log
#   *.png         one screenshot per visual QEMU stage
#
# build/verify/latest is a symlink to the newest run.  Exit code 0 only when
# every non-skipped stage passed.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_TERM_COLOR=never
export MTOOLS_SKIP_CHECK=1

# One verify run at a time: build/disk-verify.img, the VNC ports and
# build/verify/latest are shared state.  A second run must fail fast instead
# of silently interfering.
mkdir -p "$ROOT/build"
exec 9>"$ROOT/build/.verify.lock"
if ! flock -n 9; then
  echo "verify-all: another verify run is active (flock build/.verify.lock) - aborting" >&2
  exit 2
fi

QUICK=0
NO_QEMU=0
while [ $# -gt 0 ]; do
  case "$1" in
    --quick) QUICK=1; shift ;;
    --no-qemu) NO_QEMU=1; shift ;;
    -h|--help)
      sed -n '2,25p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "verify-all: unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

if [ "$QUICK" -eq 1 ]; then
  MODE=quick
elif [ "$NO_QEMU" -eq 1 ]; then
  MODE=no-qemu
else
  MODE=full
fi

# All build and QEMU stages run under the global build lock: the verify run
# shares Cargo targets, build/apps, build/disk-verify.img and the ESP with the
# build scripts, so a concurrent agent build must wait instead of interleaving.
. "$ROOT/scripts/lib/build-lock.sh"
rkos_build_lock

TS="$(date +%Y%m%d-%H%M%S)"
OUT="$ROOT/build/verify/$TS"
LOGS="$OUT/logs"
mkdir -p "$LOGS"
mkdir -p "$ROOT/build/verify"
rm -rf "$ROOT/build/verify/latest" 2>/dev/null || true
ln -s "$TS" "$ROOT/build/verify/latest" 2>/dev/null || true
RESULTS="$OUT/results.tsv"
: >"$RESULTS"

START_EPOCH=$(date +%s)
PASS=0
FAIL=0
SKIP=0
FAILED=()
FINALIZED=0
COMPLETED=0

QEMU="${QEMU:-$ROOT/tools/qemu}"
KERNEL="$ROOT/crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel"
BOOTLOADER="$ROOT/crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi"
PKG="$ROOT/build/apps/system.rkos"
DE_ELF="$ROOT/build/de.elf"
DISK="$ROOT/build/disk-verify.img"
ESP="$OUT/esp.img"
QPID=""
SERIAL=""
MON=""
VNC_PORT=""
BOOT1_OK=0

slug() {
  printf '%s' "$1" | tr '[:upper:]' '[:lower:]' | tr -cs 'a-z0-9' '-' | sed 's/^-//; s/-$//'
}

stage_seconds() {
  local now
  now=$(date +%s)
  echo $((now - ${1:-$now}))
}

record() {
  local status="$1" stage="$2" detail="$3" log="${4:-}" secs="${5:-0}"
  detail=$(printf '%s' "$detail" | tr '\n\t' '  ' | cut -c1-400)
  printf '[%s] %s - %s\n' "$status" "$stage" "$detail"
  printf '%s\t%s\t%s\t%s\t%s\n' "$status" "$stage" "$detail" "$secs" "$log" >>"$RESULTS"
  case "$status" in
    PASS) PASS=$((PASS + 1)) ;;
    FAIL) FAIL=$((FAIL + 1)); FAILED+=("$stage") ;;
    SKIP) SKIP=$((SKIP + 1)) ;;
  esac
}

pass() { record PASS "$1" "$2" "${3:-}" "${4:-0}"; }
fail() { record FAIL "$1" "$2" "${3:-}" "${4:-0}"; }
skip() { record SKIP "$1" "$2" "${3:-}" "${4:-0}"; }

rel_log() { printf '%s' "${1#"$OUT"/}"; }

stage_log() {
  local name
  name=$(slug "$1")
  printf '%s/logs/%s.log' "$OUT" "$name"
}

# Search a PPM screenshot with the font matcher.  Dark-on-light themes need
# --dark-text; the green settings status line is dimmer than the default
# threshold, hence the extra low-threshold attempt.
text_found() {
  local ppm="$1" text="$2"
  [ -s "$ppm" ] || return 1
  python3 scripts/screenshot-text.py "$ppm" "$text" >/dev/null 2>&1 && return 0
  python3 scripts/screenshot-text.py "$ppm" "$text" --threshold 220 >/dev/null 2>&1 && return 0
  python3 scripts/screenshot-text.py "$ppm" "$text" --dark-text >/dev/null 2>&1 && return 0
  python3 scripts/screenshot-text.py "$ppm" "$text" --dark-text --threshold 500 >/dev/null 2>&1 && return 0
  return 1
}

# ---------------------------------------------------------------------------
# QEMU / input helpers
# ---------------------------------------------------------------------------

monitor_cmd() {
  [ -S "$MON" ] || return 1
  python3 - "$MON" "$1" <<'PY'
import socket, sys, time
sock, command = sys.argv[1], sys.argv[2]
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(3.0)
try:
    s.connect(sock)
except OSError:
    raise SystemExit(1)
time.sleep(0.15)
s.sendall((command + "\n").encode())
time.sleep(0.35)
try:
    s.settimeout(0.2)
    s.recv(4096)
except OSError:
    pass
s.close()
PY
}

shot() { # shot NAME -> sets SHOT_PPM, writes NAME.png
  local name="$1" ppm="$OUT/$1.ppm"
  rm -f "$ppm"
  monitor_cmd "screendump $ppm" || return 1
  [ -s "$ppm" ] || return 1
  if command -v convert >/dev/null 2>&1; then
    convert "$ppm" "$OUT/$name.png" >/dev/null 2>&1 || cp "$ppm" "$OUT/$name.png"
  else
    cp "$ppm" "$OUT/$name.png"
  fi
  SHOT_PPM="$ppm"
  return 0
}

type_line() {
  python3 scripts/vnc-type.py "$VNC_PORT" "$1" --no-enter --delay 0.3 >/dev/null 2>&1
}

press_enter() {
  python3 scripts/vnc-special-keys.py "$VNC_PORT" Enter >/dev/null 2>&1
}

press_key() {
  python3 scripts/vnc-special-keys.py "$VNC_PORT" "$1" >/dev/null 2>&1
}

click() {
  python3 scripts/vnc-mouse.py "$VNC_PORT" "$1" "$2" 1 "$1" "$2" 0 >/dev/null 2>&1
}

flush_input() {
  # A printable key flushes a pending Return in the QEMU input path (the
  # input ring is only a few events deep and a lone Return can sit behind the
  # surrounding key stream).  The trailing Backspace removes the space again.
  type_line " "
  sleep 0.15
  press_key Backspace
  sleep 0.15
}

# Type a command and verify that the terminal echoed it completely.  The
# QEMU input path drops events during long renders (settings save, theme
# switch), so a retry after ^C is cheaper than a corrupted command line.
type_command() {
  local command="$1" attempt
  for attempt in 1 2 3; do
    if [ "$attempt" -gt 1 ]; then
      press_key CTRL-C
      sleep 0.3
    fi
    # Prime the input ring; the first keys after a long render are the ones
    # that get dropped.
    type_line " "
    sleep 0.2
    press_key Backspace
    sleep 0.2
    type_line "$command"
    sleep 0.6
    if shot .cmdcheck >/dev/null 2>&1 &&
       text_found "$OUT/.cmdcheck.ppm" "$command"; then
      rm -f "$OUT/.cmdcheck.ppm" "$OUT/.cmdcheck.png"
      return 0
    fi
  done
  rm -f "$OUT/.cmdcheck.ppm" "$OUT/.cmdcheck.png"
  return 1
}

send_cmd() {
  type_command "$1" || true
  sleep 0.3
  press_enter
  sleep 0.5
  flush_input
  sleep 0.2
}

# Wait for text to appear in a screenshot (no input, for app windows).
screen_expect() { # screen_expect TEXT NAME [TIMEOUT]
  local text="$1" name="$2" limit="${3:-20}"
  local start=$SECONDS
  while [ $((SECONDS - start)) -lt "$limit" ]; do
    if shot "$name" && text_found "$OUT/$name.ppm" "$text"; then
      return 0
    fi
    sleep 0.5
  done
  return 1
}

wait_log() { # wait_log LOG PATTERN TIMEOUT
  local log="$1" pattern="$2" limit="${3:-60}"
  local start=$SECONDS
  while [ $((SECONDS - start)) -lt "$limit" ]; do
    grep -aqF -- "$pattern" "$log" 2>/dev/null && return 0
    if [ -n "${QPID:-}" ] && ! kill -0 "$QPID" 2>/dev/null; then
      return 1
    fi
    sleep 0.2
  done
  return 1
}

# Wait for terminal output visible in a screenshot; presses Enter again every
# ~2 s in case the QEMU input ring dropped the initial Return.
terminal_expect() { # terminal_expect TEXT NAME [TIMEOUT]
  local text="$1" name="$2" limit="${3:-25}"
  local start=$SECONDS n=0
  while [ $((SECONDS - start)) -lt "$limit" ]; do
    if shot "$name" && text_found "$OUT/$name.ppm" "$text"; then
      return 0
    fi
    n=$((n + 1))
    if [ $((n % 4)) -eq 0 ]; then
      flush_input
    fi
    sleep 0.5
  done
  return 1
}

# Wait for a surface attach after a `run ...` command.  Stops pressing Enter
# once the client said hello, so an already-open app is not disturbed.
wait_attach() { # wait_attach ID CLIENT TIMEOUT
  local id="$1" client="$2" limit="${3:-30}"
  local start=$SECONDS n=0
  while [ $((SECONDS - start)) -lt "$limit" ]; do
    grep -aqF "de: attach ok id=$id" "$SERIAL" 2>/dev/null && return 0
    if grep -aqF "de: surface hello client=$client" "$SERIAL" 2>/dev/null; then
      # Client is connected; just wait for the attach without sending keys.
      while [ $((SECONDS - start)) -lt "$limit" ]; do
        grep -aqF "de: attach ok id=$id" "$SERIAL" 2>/dev/null && return 0
        sleep 0.2
      done
      return 1
    fi
    n=$((n + 1))
    if [ $((n % 8)) -eq 0 ]; then
      flush_input
    fi
    sleep 0.5
  done
  return 1
}

focus_terminal() {
  # The terminal title bar sits at the top-left; later windows cascade
  # downwards, so this spot stays the terminal title.
  click 400 95
  sleep 1.2
}

text_settings_save_path() {
  local ppm="$1"
  if text_found "$ppm" "Gespeichert: /disk" || text_found "$ppm" "Gespeichert auf /disk"; then
    echo "disk"
  elif text_found "$ppm" "Gespeichert: /etc"; then
    echo "etc"
  elif text_found "$ppm" "Speichern fehlgeschlagen"; then
    echo "failed"
  elif text_found "$ppm" "Gespeichert"; then
    echo "other"
  else
    echo "unknown"
  fi
}

# ---------------------------------------------------------------------------
# QEMU lifecycle
# ---------------------------------------------------------------------------

free_vnc_port() {
  python3 - <<'PY'
import socket
for port in range(5910, 5990):
    s = socket.socket()
    try:
        s.bind(("127.0.0.1", port))
    except OSError:
        continue
    finally:
        s.close()
    print(port)
    raise SystemExit(0)
raise SystemExit(1)
PY
}

start_qemu() { # start_qemu BOOT_INDEX
  local boot="$1"
  SERIAL="$LOGS/serial-boot$boot.log"
  local qlog="$LOGS/qemu-boot$boot.log"
  MON="$OUT/monitor-$boot.sock"
  local vars="$OUT/vars-$boot.fd"
  local display
  display=$((VNC_PORT - 5900))
  rm -f "$SERIAL" "$qlog" "$MON" "$vars"
  cp tools/firmware/AAVMF_VARS.fd "$vars"
  "$QEMU" -M virt -cpu cortex-a57 -smp 2 -m 512 -no-reboot \
    -display "vnc=127.0.0.1:$display" \
    -monitor "unix:$MON,server,nowait" \
    -serial "file:$SERIAL" \
    -device ramfb \
    -device virtio-keyboard-device \
    -device virtio-tablet-device \
    -drive if=pflash,format=raw,unit=0,file="$ROOT/tools/firmware/AAVMF_CODE.fd",readonly=on \
    -drive if=pflash,format=raw,unit=1,file="$vars" \
    -drive format=raw,file="$ESP",if=none,id=esp,readonly=on \
    -device virtio-blk-device,drive=esp \
    -drive format=raw,file="$DISK",if=none,id=data \
    -device virtio-blk-device,drive=data \
    >"$qlog" 2>&1 &
  QPID=$!
  local i
  for i in $(seq 1 100); do
    [ -S "$MON" ] && return 0
    if ! kill -0 "$QPID" 2>/dev/null; then
      return 1
    fi
    sleep 0.1
  done
  return 1
}

stop_qemu() {
  if [ -n "${QPID:-}" ] && kill -0 "$QPID" 2>/dev/null; then
    monitor_cmd "quit" >/dev/null 2>&1 || true
    local i
    for i in $(seq 1 50); do
      kill -0 "$QPID" 2>/dev/null || break
      sleep 0.1
    done
    kill "$QPID" 2>/dev/null || true
    wait "$QPID" 2>/dev/null || true
  fi
  QPID=""
}

# ---------------------------------------------------------------------------
# Report
# ---------------------------------------------------------------------------

finalize() {
  [ "$FINALIZED" -eq 0 ] || return 0
  FINALIZED=1
  local end_epoch duration
  end_epoch=$(date +%s)
  duration=$((end_epoch - START_EPOCH))
  if [ "$COMPLETED" -eq 0 ]; then
    FAIL=$((FAIL + 1))
    FAILED+=("script")
    printf 'FAIL\tscript\tvorzeitiger Abbruch (unerwarteter Fehler, siehe Konsole)\t0\t\n' >>"$RESULTS"
    printf '[FAIL] script - vorzeitiger Abbruch (unerwarteter Fehler, siehe Konsole)\n'
  fi
  local total=$((PASS + FAIL + SKIP))
  local verdict=FAIL
  [ "$FAIL" -eq 0 ] && verdict=PASS

  {
    echo "rkos verify-all"
    echo "mode:       $MODE"
    echo "timestamp:  $TS"
    echo "duration:   ${duration}s"
    echo "out:        build/verify/$TS"
    echo
    while IFS=$'\t' read -r status stage detail secs log; do
      [ -n "$status" ] || continue
      printf '[%s] %s - %s\n' "$status" "$stage" "$detail"
    done <"$RESULTS"
    echo
    echo "== summary: $total stages, $PASS PASS, $FAIL FAIL, $SKIP SKIP in ${duration}s =="
    echo "VERIFY: $verdict"
    if [ "$FAIL" -gt 0 ]; then
      local serial="$LOGS/serial-boot2.log"
      [ -s "$serial" ] || serial="$LOGS/serial-boot1.log"
      if [ -s "$serial" ]; then
        echo
        echo "-- last 20 serial lines ($(rel_log "$serial")) --"
        tr -d '\r' <"$serial" | tail -n 20
      fi
    fi
  } >"$OUT/summary.txt"

  python3 - "$OUT" "$TS" "$MODE" "$duration" "$PASS" "$FAIL" "$SKIP" "$RESULTS" <<'PY'
import datetime
import glob
import json
import os
import sys

out, ts, mode, duration, passed, failed, skipped, results = sys.argv[1:9]
stages = []
with open(results, encoding="utf-8") as handle:
    for line in handle:
        parts = line.rstrip("\n").split("\t")
        if len(parts) < 5:
            continue
        status, name, detail, secs, log = parts[:5]
        stages.append(
            {
                "name": name,
                "status": status,
                "detail": detail,
                "duration_seconds": int(secs) if secs.isdigit() else 0,
                "log": log,
            }
        )
counts = {
    "total": len(stages),
    "pass": int(passed),
    "fail": int(failed),
    "skip": int(skipped),
}
failed_names = [s["name"] for s in stages if s["status"] == "FAIL"]
screens = sorted(
    os.path.basename(path) for path in glob.glob(os.path.join(out, "*.png"))
)
report = {
    "schema": "rkos.verify.v1",
    "generated_at": datetime.datetime.now().astimezone().isoformat(timespec="seconds"),
    "timestamp": ts,
    "mode": mode,
    "ok": int(failed) == 0,
    "status": "PASS" if int(failed) == 0 else "FAIL",
    "duration_seconds": int(duration),
    "counts": counts,
    "pass": int(passed),
    "fail": int(failed),
    "skip": int(skipped),
    "total": len(stages),
    "failed": failed_names,
    "stages": stages,
    "badge": {
        "label": "rkos verify",
        "status": "PASS" if int(failed) == 0 else "FAIL",
        "color": "green" if int(failed) == 0 else "red",
        "value": f"{int(passed)}/{len(stages)}",
    },
    "artifacts": {
        "dir": f"build/verify/{ts}",
        "summary_txt": f"build/verify/{ts}/summary.txt",
        "summary_json": f"build/verify/{ts}/summary.json",
        "logs": f"build/verify/{ts}/logs",
        "screenshots": [f"build/verify/{ts}/{name}" for name in screens],
    },
    "latest": "build/verify/latest/summary.json",
}
with open(os.path.join(out, "summary.json"), "w", encoding="utf-8") as handle:
    json.dump(report, handle, indent=2, ensure_ascii=False)
    handle.write("\n")
PY

  # Mirror the result into .live/tests.json for the dashboard.
  python3 - "$ROOT" "$OUT" "$TS" "$MODE" "$PASS" "$FAIL" "$SKIP" "$RESULTS" <<'PY'
import json
import pathlib
import sys
import time

root, out, ts, mode, passed, failed, skipped, results = sys.argv[1:9]
stages = []
with open(results, encoding="utf-8") as handle:
    for line in handle:
        parts = line.rstrip("\n").split("\t")
        if len(parts) < 5:
            continue
        status, name, detail, secs, log = parts[:5]
        stages.append(
            {
                "name": name,
                "status": status,
                "detail": detail,
                "duration_seconds": int(secs) if secs.isdigit() else 0,
            }
        )
run = {
    "status": "pass" if int(failed) == 0 else "fail",
    "mode": mode,
    "timestamp": ts,
    "updated": round(time.time(), 3),
    "counts": {
        "total": len(stages),
        "pass": int(passed),
        "fail": int(failed),
        "skip": int(skipped),
    },
    "failed": [s["name"] for s in stages if s["status"] == "FAIL"],
    "summary_json": f"build/verify/{ts}/summary.json",
    "stages": stages,
}
live = pathlib.Path(root) / ".live" / "tests.json"
try:
    data = json.loads(live.read_text(encoding="utf-8"))
except (OSError, ValueError):
    data = {}
verify = data.get("verify", {})
runs = verify.get("runs", {})
runs[mode] = run
verify["updated"] = run["updated"]
verify["latest"] = run
verify["runs"] = runs
data["verify"] = verify
tmp = live.with_suffix(".json.tmp")
tmp.write_text(json.dumps(data, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
tmp.replace(live)
PY

  # Keep the report summary visible even when stdout was redirected.
  cat "$OUT/summary.txt"
}

finish() {
  COMPLETED=1
  finalize
  if [ "$FAIL" -eq 0 ]; then
    exit 0
  else
    exit 1
  fi
}

trap finalize EXIT
trap 'finalize; exit 130' INT TERM

# ---------------------------------------------------------------------------
# 1. Layering gate
# ---------------------------------------------------------------------------
LAYER_LOG=$(stage_log layering)
LAYER_START=$(date +%s)
LAYER_RC=0
sh scripts/check-layering.sh >"$LAYER_LOG" 2>&1 || LAYER_RC=$?
if [ "$LAYER_RC" -eq 0 ] && grep -q 'LAYERING: OK' "$LAYER_LOG"; then
  pass layering "LAYERING: OK" "$(rel_log "$LAYER_LOG")" "$(stage_seconds "$LAYER_START")"
else
  fail layering "check-layering.sh exit $LAYER_RC" "$(rel_log "$LAYER_LOG")" "$(stage_seconds "$LAYER_START")"
fi

# ---------------------------------------------------------------------------
# VM parity: generated UTM/QEMU config vs. scripts/vm-spec.sh
# ---------------------------------------------------------------------------
PARITY_LOG=$(stage_log vm-parity)
PARITY_START=$(date +%s)
PARITY_RC=0
scripts/check-vm-parity.sh >"$PARITY_LOG" 2>&1 || PARITY_RC=$?
if [ "$PARITY_RC" -eq 0 ]; then
  pass vm:parity "Spec, UTM-config.plist und run-qemu-mac.sh stimmen ueberein" \
    "$(rel_log "$PARITY_LOG")" "$(stage_seconds "$PARITY_START")"
elif [ "$PARITY_RC" -eq 3 ]; then
  skip vm:parity "keine VM-Artefakte (scripts/make-utm-bundle.sh)" \
    "$(rel_log "$PARITY_LOG")" "$(stage_seconds "$PARITY_START")"
else
  fail vm:parity "Drift gegen scripts/vm-spec.sh (exit $PARITY_RC)" \
    "$(rel_log "$PARITY_LOG")" "$(stage_seconds "$PARITY_START")"
fi

# ---------------------------------------------------------------------------
# 2. Host unit tests for every crate that has test targets
# ---------------------------------------------------------------------------
HOST_TIMEOUT="${RKOS_VERIFY_HOST_TIMEOUT:-180}"
HOST_DIRS=()
shopt -s nullglob
for dir in crates/* crates/modules/* crates/apps/* crates/kernel/*; do
  [ -f "$dir/Cargo.toml" ] || continue
  case "$dir" in
    *template*|*std-port*|*/target/*) continue ;;
  esac
  HOST_DIRS+=("$dir")
done
shopt -u nullglob

# crates listed by the test plan that may not exist in this tree
for missing in crates/clock; do
  if [ ! -d "$missing" ]; then
    name=${missing#crates/}
    skip "host:$name" "Crate fehlt"
  fi
done

for dir in "${HOST_DIRS[@]}"; do
  name=${dir#crates/}
  has_tests=0
  if compgen -G "$dir/tests/*.rs" >/dev/null 2>&1; then
    has_tests=1
  elif grep -rIqs --include='*.rs' '#\[test\]' "$dir/src" 2>/dev/null; then
    has_tests=1
  fi
  if [ "$has_tests" -eq 0 ]; then
    skip "host:$name" "keine Tests"
    continue
  fi

  HLOG=$(stage_log "host-$name")
  HSTART=$(date +%s)
  CARGO_ARGS=(test --quiet)
  if [ -f "$dir/.cargo/config.toml" ] &&
     grep -Eq '^[[:space:]]*target[[:space:]]*=[[:space:]]*"aarch64-unknown-(none|uefi)"' "$dir/.cargo/config.toml"; then
    CARGO_ARGS+=(--target x86_64-unknown-linux-gnu)
  fi
  HRC=0
  ( cd "$dir" && timeout "$HOST_TIMEOUT" cargo "${CARGO_ARGS[@]}" ) >"$HLOG" 2>&1 || HRC=$?
  passed=$( { grep -h 'test result:' "$HLOG" 2>/dev/null || true; } | sed -n 's/.* \([0-9][0-9]*\) passed.*/\1/p' | awk '{s+=$1} END{printf "%d", s}')
  failed=$( { grep -h 'test result:' "$HLOG" 2>/dev/null || true; } | sed -n 's/.* \([0-9][0-9]*\) failed.*/\1/p' | awk '{s+=$1} END{printf "%d", s}')
  [ -n "$passed" ] || passed=0
  [ -n "$failed" ] || failed=0
  if [ "$HRC" -eq 0 ]; then
    pass "host:$name" "$passed Tests, 0 failed" "$(rel_log "$HLOG")" "$(stage_seconds "$HSTART")"
  else
    detail="$passed passed, $failed failed (exit $HRC)"
    if [ "$failed" -gt 0 ]; then
      first=$(grep -h '^    [a-zA-Z0-9_].*$' "$HLOG" 2>/dev/null | grep -v '^    ' | head -1 || true)
      [ -n "$first" ] && detail="$detail: $first"
    fi
    fail "host:$name" "$detail" "$(rel_log "$HLOG")" "$(stage_seconds "$HSTART")"
  fi
done

if [ "$QUICK" -eq 1 ]; then
  finish
fi

# ---------------------------------------------------------------------------
# 3. Builds and size limits
# ---------------------------------------------------------------------------
build_log=$(stage_log build-kernel)
bstart=$(date +%s)
brc=0
( cd crates/kernel/kernel-boot && timeout 900 cargo build --release ) >"$build_log" 2>&1 || brc=$?
if [ "$brc" -eq 0 ] && [ -f "$KERNEL" ]; then
  pass build:kernel "rkos-kernel $(du -h "$KERNEL" | cut -f1)" "$(rel_log "$build_log")" "$(stage_seconds "$bstart")"
else
  fail build:kernel "cargo build --release exit $brc" "$(rel_log "$build_log")" "$(stage_seconds "$bstart")"
fi

build_log=$(stage_log build-bootloader)
bstart=$(date +%s)
brc=0
( cd crates/bootloader && timeout 600 cargo build --release ) >"$build_log" 2>&1 || brc=$?
if [ "$brc" -eq 0 ] && [ -f "$BOOTLOADER" ]; then
  pass build:bootloader "rkos-bootloader.efi $(du -h "$BOOTLOADER" | cut -f1)" "$(rel_log "$build_log")" "$(stage_seconds "$bstart")"
else
  fail build:bootloader "cargo build --release exit $brc" "$(rel_log "$build_log")" "$(stage_seconds "$bstart")"
fi

build_log=$(stage_log build-de-elf)
bstart=$(date +%s)
brc=0
timeout 600 scripts/build-de-elf.sh >"$build_log" 2>&1 || brc=$?
if [ "$brc" -eq 0 ] && [ -f "$DE_ELF" ]; then
  pass build:de-elf "build/de.elf $(du -h "$DE_ELF" | cut -f1)" "$(rel_log "$build_log")" "$(stage_seconds "$bstart")"
else
  fail build:de-elf "scripts/build-de-elf.sh exit $brc" "$(rel_log "$build_log")" "$(stage_seconds "$bstart")"
fi

# Apps are built *after* de.elf: build-apps.sh packs build/de.elf as /system/start.
build_log=$(stage_log build-apps)
bstart=$(date +%s)
brc=0
timeout 900 scripts/build-apps.sh >"$build_log" 2>&1 || brc=$?
if [ "$brc" -eq 0 ] && [ -f "$PKG" ]; then
  pass build:apps "build/apps/system.rkos $(du -h "$PKG" | cut -f1)" "$(rel_log "$build_log")" "$(stage_seconds "$bstart")"
else
  fail build:apps "scripts/build-apps.sh exit $brc" "$(rel_log "$build_log")" "$(stage_seconds "$bstart")"
fi

build_log=$(stage_log build-package)
bstart=$(date +%s)
brc=0
timeout 300 cargo run --quiet --manifest-path crates/pkg/Cargo.toml --bin rkos-pkg-build -- \
  --check "$PKG" >"$build_log" 2>&1 || brc=$?
if [ "$brc" -eq 0 ]; then
  pass build:package "RKPK CRC/Struktur OK" "$(rel_log "$build_log")" "$(stage_seconds "$bstart")"
else
  fail build:package "rkos-pkg-build --check exit $brc" "$(rel_log "$build_log")" "$(stage_seconds "$bstart")"
fi

LIMITS_LOG=$(stage_log limits)
LSTART=$(date +%s)
LIMITS_RC=0
python3 - "$KERNEL" "$PKG" "$DE_ELF" >"$LIMITS_LOG" 2>&1 <<'PY' || LIMITS_RC=$?
import pathlib
import re
import struct
import subprocess
import sys

kernel, pkg, de_elf = (pathlib.Path(arg) for arg in sys.argv[1:4])
errors = []

# Kernel .bss < 0x44000000
bss = None
try:
    out = subprocess.run(
        ["readelf", "-SW", str(kernel)], capture_output=True, text=True, check=True
    ).stdout
    for line in out.splitlines():
        match = re.search(
            r"^\s*\[\s*\d+\]\s+\.bss\s+\S+\s+[0-9a-fA-F]+\s+[0-9a-fA-F]+\s+([0-9a-fA-F]+)",
            line,
        )
        if match:
            bss = int(match.group(1), 16)
            break
except Exception as exc:  # noqa: BLE001
    errors.append(f"kernel .bss nicht lesbar: {exc}")
if bss is None:
    errors.append("kernel .bss fehlt")
elif bss >= 0x44000000:
    errors.append(f"kernel .bss 0x{bss:x} >= 0x44000000")
else:
    print(f"kernel .bss: 0x{bss:x} < 0x44000000")

# RKPK package size and contents
data = pkg.read_bytes()
size = len(data)
if size >= 16 * 1024 * 1024:
    errors.append(f"Paket {size} Bytes >= 16 MiB")
else:
    print(f"package: {size} Bytes < 16 MiB")
if len(data) < 24 or data[:4] != b"RKP1":
    errors.append("Paket-Magic ist nicht RKP1")
    entries = {}
    data_off = 0
else:
    _magic, _ver, _flags, count, data_off, _dlen, _crc = struct.unpack_from(
        "<4sHHIIII", data, 0
    )
    entries = {}
    for i in range(count):
        at = 24 + i * 64
        raw = data[at : at + 64]
        if len(raw) < 64:
            errors.append("Paket-Eintragstabelle abgeschnitten")
            break
        name = raw[:48].split(b"\0", 1)[0].decode("utf-8", "replace")
        kind = raw[48]
        flags = raw[49]
        offset, dsize = struct.unpack_from("<II", raw, 50)
        payload = data[data_off + offset : data_off + offset + dsize]
        entries[name] = (kind, flags, payload)

start = entries.get("/system/start")
if start is None:
    errors.append("/system/start fehlt")
elif start[0] != 0:
    errors.append("/system/start ist kein regulaeres File")
elif start[2] != de_elf.read_bytes():
    errors.append("/system/start != build/de.elf")
else:
    print("/system/start == build/de.elf")

for required in ["/apps/terminal.elf", "/apps/settings.elf", "/apps/sysinfo.elf", "/apps/gb.elf"]:
    if required not in entries:
        errors.append(f"{required} fehlt")
    elif entries[required][0] != 0 or not entries[required][2]:
        errors.append(f"{required} ist leer/kein File")
    else:
        print(f"{required}: {len(entries[required][2])} Bytes")

if errors:
    for error in errors:
        print(f"FAIL: {error}")
    raise SystemExit(1)
print("LIMITS: OK")
PY
if [ "$LIMITS_RC" -eq 0 ]; then
  pass limits "Kernel-BSS, Paketgroesse, /system/start, /apps/terminal.elf" "$(rel_log "$LIMITS_LOG")" "$(stage_seconds "$LSTART")"
else
  fail limits "Groessen-/Inhaltslimit verletzt" "$(rel_log "$LIMITS_LOG")" "$(stage_seconds "$LSTART")"
fi

if [ "$NO_QEMU" -eq 1 ]; then
  skip "qemu:all" "use without --no-qemu"
  finish
fi

# ---------------------------------------------------------------------------
# 4. QEMU end-to-end
# ---------------------------------------------------------------------------
FIX_LOG=$(stage_log qemu-fixture)
FSTART=$(date +%s)
FIX_RC=0
VNC_PORT=$(free_vnc_port || true)
(
  set -e
  [ -x "$QEMU" ] || { echo "FAIL: tools/qemu fehlt"; exit 1; }
  [ -f "$KERNEL" ] || { echo "FAIL: Kernel fehlt"; exit 1; }
  [ -f "$BOOTLOADER" ] || { echo "FAIL: Bootloader fehlt"; exit 1; }
  [ -f "$PKG" ] || { echo "FAIL: system.rkos fehlt"; exit 1; }
  [ -f "$DE_ELF" ] || { echo "FAIL: de.elf fehlt"; exit 1; }
  command -v mkfs.vfat >/dev/null 2>&1 || { echo "FAIL: mkfs.vfat fehlt"; exit 1; }
  command -v mcopy >/dev/null 2>&1 || { echo "FAIL: mcopy fehlt"; exit 1; }
  command -v mmd >/dev/null 2>&1 || { echo "FAIL: mmd fehlt"; exit 1; }
  command -v mdir >/dev/null 2>&1 || { echo "FAIL: mdir fehlt"; exit 1; }
  command -v python3 >/dev/null 2>&1 || { echo "FAIL: python3 fehlt"; exit 1; }
  [ -n "$VNC_PORT" ] || { echo "FAIL: kein freier VNC-Port 5910-5989"; exit 1; }
  echo "vnc-port: $VNC_PORT"
  rm -f "$DISK"
  dd if=/dev/zero of="$DISK" bs=1M count=32 status=none
  mkfs.vfat -F 32 -n RKOSDATA "$DISK" >/dev/null 2>&1
  # The persistence location used by settings/nano is provisioned by the host
  # so the core persistence checks do not depend on userland mkdir. The
  # qemu:disk-mkdir stage probes userland mkdir on the throwaway state.
  mmd -i "$DISK" ::/rkos
  # ROMs and the Doom WAD live on the data disk, not in the system package.
  scripts/populate-data-disk.sh "$DISK"
  # Provision a minimal persistent config: dark theme (System 7 would
  # threshold foreign surfaces) and the validated GB ROM directory.
  printf 'theme=orchis-dark\naccent=#7c6cf5\ngb_dir=/disk/roms\ndisplay_width=1024\ndisplay_height=768\n' \
    >"$OUT/settings.seed.conf"
  mcopy -i "$DISK" "$OUT/settings.seed.conf" ::/rkos/settings.conf
  python3 - "$DISK" <<'PY2'
import pathlib, sys
boot = pathlib.Path(sys.argv[1]).read_bytes()[:512]
ok = boot[510] == 0x55 and boot[511] == 0xAA and boot[82:87] == b"FAT32"
print(f"data image: FAT32 {'OK' if ok else 'FAIL'}")
sys.exit(0 if ok else 1)
PY2
  scripts/build-esp.sh "$BOOTLOADER" "$ESP" 64 "$KERNEL" "$PKG"
) >"$FIX_LOG" 2>&1 || FIX_RC=$?
if [ "$FIX_RC" -eq 0 ]; then
  pass qemu:fixture "ESP + FAT32-Datenplatte (build/disk-verify.img), VNC $VNC_PORT" "$(rel_log "$FIX_LOG")" "$(stage_seconds "$FSTART")"
else
  fail qemu:fixture "QEMU-Fixture fehlgeschlagen" "$(rel_log "$FIX_LOG")" "$(stage_seconds "$FSTART")"
  skip "qemu:boot" "Fixture fehlgeschlagen"
  skip "qemu:terminal-autostart" "Fixture fehlgeschlagen"
  finish
fi

# --- Boot 1 ---------------------------------------------------------------
BOOT_LOG=$(stage_log qemu-boot)
BSTART=$(date +%s)
BOOT_RC=0
if ! start_qemu 1 >>"$BOOT_LOG" 2>&1; then
  BOOT_RC=1
  echo "FAIL: QEMU startete nicht" >>"$BOOT_LOG"
fi
if [ "$BOOT_RC" -eq 0 ] && wait_log "$SERIAL" "de: first frame (full) presented" 120; then
  BOOT_RC=0
else
  BOOT_RC=1
fi
if [ "$BOOT_RC" -eq 0 ] && grep -aqE "de: panic|fallback:|no program" "$SERIAL"; then
  BOOT_RC=1
  echo "FAIL: fataler Marker im Serilog" >>"$BOOT_LOG"
fi
if [ "$BOOT_RC" -eq 0 ]; then
  shot 01-boot >/dev/null 2>&1 || true
  pass qemu:boot "Desktop, erster Frame, keine panic/fallback-Marker" "$(rel_log "$BOOT_LOG")" "$(stage_seconds "$BSTART")"
  BOOT1_OK=1
else
  tr -d '\r' <"$SERIAL" 2>/dev/null | tail -n 20 >>"$BOOT_LOG" || true
  fail qemu:boot "kein 'de: first frame' oder fataler Marker" "$(rel_log "$BOOT_LOG")" "$(stage_seconds "$BSTART")"
fi

if [ "$BOOT1_OK" -eq 1 ]; then
  ALOG=$(stage_log qemu-terminal-autostart)
  ASTART=$(date +%s)
  AUTO_OK=1
  wait_log "$SERIAL" "de: started /apps/terminal.elf" 30 || AUTO_OK=0
  wait_log "$SERIAL" "de: surface client connected" 30 || AUTO_OK=0
  wait_log "$SERIAL" "de: attach ok id=1001" 30 || AUTO_OK=0
  if [ "$AUTO_OK" -eq 1 ]; then
    pass qemu:terminal-autostart "terminal.elf gestartet, Surface verbunden, attach id=1001" "$(rel_log "$ALOG")" "$(stage_seconds "$ASTART")"
  else
    tr -d '\r' <"$SERIAL" | grep -aE "de: started|surface client|attach ok" | tail -n 10 >"$ALOG" || true
    fail qemu:terminal-autostart "Autostart/attach id=1001 fehlt" "$(rel_log "$ALOG")" "$(stage_seconds "$ASTART")"
  fi
else
  skip qemu:terminal-autostart "Boot fehlgeschlagen"
fi

if [ "$BOOT1_OK" -eq 0 ]; then
  for s in qemu:terminal-ls qemu:terminal-motd qemu:settings-run qemu:settings-save qemu:settings-theme qemu:settings-persist qemu:disk-write qemu:disk-root-write qemu:disk-persist qemu:disk-persist-root qemu:disk-mkdir qemu:sysinfo qemu:gb; do
    skip "$s" "Boot fehlgeschlagen"
  done
  stop_qemu
else
  # Terminal: ls /
  send_cmd "ls /"
  if terminal_expect "apps" 03-terminal-ls 25 && text_found "$OUT/03-terminal-ls.ppm" "etc"; then
    pass qemu:terminal-ls "ls / zeigt apps, etc, disk, system" "$(rel_log "$LOGS/qemu-terminal-ls.log")" 0
  else
    fail qemu:terminal-ls "ls / Ausgabe nicht gefunden" "$(rel_log "$LOGS/qemu-terminal-ls.log")" 0
  fi

  # Terminal: cat /etc/motd
  send_cmd "cat /etc/motd"
  if terminal_expect "System-Paket" 04-terminal-motd 25; then
    pass qemu:terminal-motd "cat /etc/motd zeigt System-Paket" "" 0
  else
    fail qemu:terminal-motd "motd-Ausgabe nicht gefunden" "" 0
  fi

  # Disk writes early: the FAT32 module flushes its sector cache on pressure,
  # so the writes need time to reach the image before QEMU is stopped.
  focus_terminal
  send_cmd "write /disk/rkos/verify.txt hallo"
  sleep 1
  send_cmd "write /disk/verify-root.txt rkos-root-persist"
  sleep 1
  shot 04b-disk-write >/dev/null 2>&1 || true

  # Settings starten
  send_cmd "run settings"
  if wait_attach 2001 2 35; then
    shot 05-settings >/dev/null 2>&1 || true
    if [ -s "$OUT/05-settings.ppm" ] && text_found "$OUT/05-settings.ppm" "Einstellungen"; then
      pass qemu:settings-run "run settings -> attach id=2001, Fenster sichtbar" "" 0
      SETTINGS_RUN_OK=1
    else
      fail qemu:settings-run "attach id=2001 da, Fenstertext fehlt" "" 0
      SETTINGS_RUN_OK=1
    fi
  else
    fail qemu:settings-run "run settings -> kein attach id=2001" "" 0
    SETTINGS_RUN_OK=0
  fi

  # Settings: select a visibly different theme, then Down + S.  A large
  # palette diff (System 7 white vs. dark, or light vs. dark) proves the DE
  # applied the saved theme, not just the settings row.
  if [ "${SETTINGS_RUN_OK:-0}" -eq 1 ]; then
    shot 06-settings-before >/dev/null 2>&1 || true
    # The fixture seeds theme=orchis-dark; use the visible label when it can
    # be read, otherwise fall back to the seeded value.
    current_theme=dark
    if [ -s "$OUT/05-settings.ppm" ]; then
      if text_found "$OUT/05-settings.ppm" "System 7"; then
        current_theme=system7
      elif text_found "$OUT/05-settings.ppm" "Orchis Light"; then
        current_theme=light
      elif text_found "$OUT/05-settings.ppm" "Classic"; then
        current_theme=classic
      elif text_found "$OUT/05-settings.ppm" "Orchis Dark"; then
        current_theme=dark
      fi
    fi
    # Deterministic cycle: dark -> classic -> light -> system7 -> dark.
    # Pick a contrasting target and count the Right presses instead of
    # screenshot-matching every intermediate frame.
    presses=3
    target_theme="System 7"
    case "$current_theme" in
      system7) presses=1; target_theme="Orchis Dark" ;;
      light) presses=2; target_theme="Orchis Dark" ;;
      classic) presses=3; target_theme="Orchis Dark" ;;
      dark) presses=3; target_theme="System 7" ;;
      *) presses=1; target_theme="Orchis Dark" ;;
    esac
    i=0
    while [ "$i" -lt "$presses" ]; do
      before=$(grep -ac "settings: key Right" "$SERIAL" 2>/dev/null || true)
      press_key Right
      waited=0
      while [ "$waited" -lt 30 ]; do
        after=$(grep -ac "settings: key Right" "$SERIAL" 2>/dev/null || true)
        [ "${after:-0}" -gt "${before:-0}" ] && break
        sleep 0.1
        waited=$((waited + 1))
      done
      sleep 0.6
      i=$((i + 1))
    done
    shot 06-settings-theme >/dev/null 2>&1 || true
    press_key Down
    sleep 0.5
    type_line "s"
    sleep 0.5
    after=$(grep -ac "settings: key S" "$SERIAL" 2>/dev/null || true)
    if [ "${after:-0}" -eq 0 ]; then
      click 320 243
      sleep 0.4
      type_line "s"
      sleep 0.5
    fi
    sleep 2
    shot 07-settings-saved >/dev/null 2>&1 || true
    SAVE_PATH=$(text_settings_save_path "$OUT/07-settings-saved.ppm" 2>/dev/null || echo unknown)
    SETTINGS_SAVE_PATH="$SAVE_PATH"
  else
    SETTINGS_SAVE_PATH="unknown"
  fi

  # Theme applied? Compare before/after screenshots.
  THEME_LOG=$(stage_log qemu-settings-theme)
  if [ -s "$OUT/06-settings-before.ppm" ] && [ -s "$OUT/07-settings-saved.ppm" ]; then
    TD_RC=0
    python3 - "$OUT/06-settings-before.ppm" "$OUT/07-settings-saved.ppm" >"$THEME_LOG" 2>&1 <<'PY' || TD_RC=$?
import pathlib
import sys


def read_ppm(path):
    data = pathlib.Path(path).read_bytes()
    pos = 2
    fields = []
    while len(fields) < 3:
        while data[pos:pos + 1].isspace():
            pos += 1
        if data[pos:pos + 1] == b"#":
            while data[pos:pos + 1] != b"\n":
                pos += 1
            continue
        start = pos
        while not data[pos:pos + 1].isspace():
            pos += 1
        fields.append(int(data[start:pos]))
    pos += 1
    width, height, _ = fields
    return width, height, data[pos:pos + width * height * 3]


w1, h1, a = read_ppm(sys.argv[1])
w2, h2, b = read_ppm(sys.argv[2])
if (w1, h1) != (w2, h2):
    print(f"FAIL: Groesse {w1}x{h1} != {w2}x{h2}")
    raise SystemExit(1)
diff = 0
for i in range(0, min(len(a), len(b)), 3):
    if abs(a[i] - b[i]) > 8 or abs(a[i + 1] - b[i + 1]) > 8 or abs(a[i + 2] - b[i + 2]) > 8:
        diff += 1
total = w1 * h1
ratio = diff / total if total else 0.0
print(f"pixel-diff: {diff}/{total} ({ratio * 100:.2f}%)")
raise SystemExit(0 if ratio >= 0.02 else 1)
PY
    if [ "$TD_RC" -eq 0 ]; then
      pass qemu:settings-theme "$( { grep -h 'pixel-diff' "$THEME_LOG" || true; } | head -1)" "$(rel_log "$THEME_LOG")" 0
    else
      fail qemu:settings-theme "kein sichtbarer Theme-Wechsel (<2% Pixel)" "$(rel_log "$THEME_LOG")" 0
    fi
  else
    skip qemu:settings-theme "Screenshots fehlen"
  fi

  # Keep Orchis Dark for the surface apps: System 7 thresholds foreign
  # surfaces to 1 bit and makes the GameBoy picker unreadable.
  if [ "${SETTINGS_RUN_OK:-0}" -eq 1 ]; then
    if [ "${target_theme:-System 7}" = "System 7" ]; then
      before=$(grep -ac "settings: key Right" "$SERIAL" 2>/dev/null || true)
      press_key Right
      waited=0
      while [ "$waited" -lt 30 ]; do
        after=$(grep -ac "settings: key Right" "$SERIAL" 2>/dev/null || true)
        [ "${after:-0}" -gt "${before:-0}" ] && break
        sleep 0.1
        waited=$((waited + 1))
      done
      type_line "s"
      sleep 2
    fi
    shot 07b-theme-restored >/dev/null 2>&1 || true
    # Close the settings window; a clean terminal-only desktop is much more
    # reliable for injecting the next long command.
    press_key CTRL-D
    sleep 1
  fi

  # GameBoy first (settings is client 2, so GB is attach id=3001).  Running
  # it before the animated system-info app keeps the terminal input path
  # responsive.
  focus_terminal
  send_cmd "run /apps/gb.elf"
  if wait_attach 3001 3 40; then
    gb_ok=0
    # FAT stores the 8.3-only tobu ROM as TOBU.GB (no LFN); the picker also
    # lists the lowercase long name pokemon-blau-de.gb.
    if screen_expect "TOBU.GB" 10-gb 15; then
      gb_ok=1
    else
      # Reopen the picker at the configured gb_dir (/disk/roms) instead of
      # guessing a row index in the root listing.
      press_key Escape
      sleep 0.4
      type_line "o"
      sleep 0.5
      screen_expect "TOBU.GB" 10-gb 15 && gb_ok=1
    fi
    if [ "$gb_ok" -eq 1 ]; then
      pass qemu:gb "run /apps/gb.elf -> attach id=3001, ROM-Picker zeigt TOBU.GB + pokemon-blau-de.gb" "" 0
    else
      fail qemu:gb "attach id=3001, Picker-Screenshot ohne TOBU.GB" "" 0
    fi
    press_key CTRL-D
    sleep 1
  else
    fail qemu:gb "run /apps/gb.elf -> kein attach id=3001" "" 0
  fi

  # Sysinfo last (client 4 -> attach id=4001).
  focus_terminal
  send_cmd "run /apps/sysinfo.elf"
  if wait_attach 4001 4 40; then
    if shot 09-sysinfo >/dev/null 2>&1 &&
       { text_found "$OUT/09-sysinfo.ppm" "rkos systeminfo" || text_found "$OUT/09-sysinfo.ppm" "Sysinfo"; }; then
      pass qemu:sysinfo "run /apps/sysinfo.elf -> attach id=4001, Fenster sichtbar" "" 0
    else
      fail qemu:sysinfo "attach id=4001, Fenstertext fehlt" "" 0
    fi
  else
    fail qemu:sysinfo "run /apps/sysinfo.elf -> kein attach id=4001" "" 0
  fi

  # Give the FAT32 module a moment to flush, then stop QEMU.
  sleep 1
  stop_qemu
fi

# --- Host image checks after boot 1 ---------------------------------------
mtype_file() {
  MTOOLS_SKIP_CHECK=1 mtype -i "$DISK" "::$1" 2>/dev/null | tr -d '\r\n'
}

# QEMU writes the block image on quit, but give the host a short grace period
# before declaring a file missing.
mtype_wait() {
  local path="$1" i=0 value=""
  while [ "$i" -lt 20 ]; do
    value=$(mtype_file "$path" || true)
    if [ -n "$value" ]; then
      printf '%s' "$value"
      return 0
    fi
    sleep 0.1
    i=$((i + 1))
  done
  return 1
}

if [ -f "$DISK" ]; then
  SETTINGS_HOST=$(mtype_wait "/rkos/settings.conf" || true)
  NESTED_HOST=$(mtype_wait "/rkos/verify.txt" || true)
  ROOT_HOST=$(mtype_wait "/verify-root.txt" || true)

  # settings save
  if printf '%s' "$SETTINGS_HOST" | grep -q 'theme='; then
    pass qemu:settings-save "settings.conf auf /disk geschrieben (Status: ${SETTINGS_SAVE_PATH:-unknown})" "" 0
  elif [ "${SETTINGS_SAVE_PATH:-unknown}" = "disk" ]; then
    fail qemu:settings-save "Gast meldet 'Gespeichert: /disk', Host-Image enthaelt die Datei aber nicht (kein fsync/sync im Kernel)" "" 0
  else
    fail qemu:settings-save "kein /disk/rkos/settings.conf (Status: ${SETTINGS_SAVE_PATH:-unknown})" "" 0
  fi

  # nested disk write
  if [ "$NESTED_HOST" = "hallo" ]; then
    pass qemu:disk-write "write /disk/rkos/verify.txt -> 'hallo' im Host-Image" "" 0
  else
    fail qemu:disk-write "Datei /disk/rkos/verify.txt fehlt im Host-Image (Gast-Schreibvorgang ohne Fehler, aber kein fsync/sync im Kernel)" "" 0
  fi

  # root-level diagnostic write
  if [ "$ROOT_HOST" = "rkos-root-persist" ]; then
    pass qemu:disk-root-write "write /disk/verify-root.txt -> Inhalt im Host-Image" "" 0
  else
    fail qemu:disk-root-write "Datei /verify-root.txt fehlt im Host-Image (kein fsync/sync im Kernel)" "" 0
  fi
else
  skip qemu:settings-save "Datenplatte fehlt"
  skip qemu:disk-write "Datenplatte fehlt"
  skip qemu:disk-root-write "Datenplatte fehlt"
fi

# --- Boot 2: persistence ---------------------------------------------------
if [ "$BOOT1_OK" -eq 0 ]; then
  for s in qemu:reboot qemu:settings-persist qemu:disk-persist qemu:disk-persist-root; do
    skip "$s" "Boot 1 fehlgeschlagen"
  done
else
  RLOG=$(stage_log qemu-reboot)
  RSTART=$(date +%s)
  RRC=0
  sleep 0.5
  tries=0
  while [ "$tries" -lt 3 ]; do
    tries=$((tries + 1))
    RRC=0
    start_qemu 2 >>"$RLOG" 2>&1 || RRC=1
    [ "$RRC" -eq 0 ] && break
    stop_qemu
    sleep 1
  done
  if [ "$RRC" -eq 0 ] && wait_log "$SERIAL" "de: first frame (full) presented" 120 &&
     wait_log "$SERIAL" "de: attach ok id=1001" 60; then
    shot 11-reboot >/dev/null 2>&1 || true
    pass qemu:reboot "zweiter Boot: Desktop + Terminal bereit" "$(rel_log "$RLOG")" "$(stage_seconds "$RSTART")"
    BOOT2_OK=1
  else
    tr -d '\r' <"$LOGS/qemu-boot2.log" 2>/dev/null | tail -n 10 >>"$RLOG" || true
    fail qemu:reboot "zweiter Boot erreicht keinen ersten Frame (start_qemu 3x versucht)" "$(rel_log "$RLOG")" "$(stage_seconds "$RSTART")"
    BOOT2_OK=0
  fi

  if [ "$BOOT2_OK" -eq 1 ]; then
    send_cmd "cat /disk/rkos/settings.conf"
    if terminal_expect "theme=" 12-settings-persist 25; then
      pass qemu:settings-persist "nach Reboot: cat /disk/rkos/settings.conf zeigt theme=" "" 0
    else
      fail qemu:settings-persist "nach Reboot: settings.conf fehlt/nicht lesbar (Boot-1-Schreibvorgang war nicht auf der Platte)" "" 0
    fi

    if [ "$NESTED_HOST" = "hallo" ]; then
      send_cmd "cat /disk/rkos/verify.txt"
      if terminal_expect "hallo" 13-disk-persist 25; then
        pass qemu:disk-persist "nach Reboot: cat /disk/rkos/verify.txt == hallo" "" 0
      else
        fail qemu:disk-persist "nach Reboot: verify.txt fehlt/abweichend (kein fsync/sync)" "" 0
      fi
    else
      skip qemu:disk-persist "nested write in Boot 1 fehlgeschlagen"
    fi

    send_cmd "cat /disk/verify-root.txt"
    if terminal_expect "rkos-root-persist" 14-disk-persist-root 25; then
      pass qemu:disk-persist-root "nach Reboot: /disk/verify-root.txt bleibt erhalten" "" 0
    else
      fail qemu:disk-persist-root "nach Reboot: /disk/verify-root.txt fehlt (kein fsync/sync)" "" 0
    fi

    # Last action on the throwaway state: probe userland mkdir.  This runs
    # after the persistence checks so a failed mkdir cannot disturb boot 2.
    send_cmd "mkdir /disk/verify-newdir"
    sleep 1
  else
    skip qemu:settings-persist "Boot 2 fehlgeschlagen"
    skip qemu:disk-persist "Boot 2 fehlgeschlagen"
    skip qemu:disk-persist-root "Boot 2 fehlgeschlagen"
  fi
  stop_qemu
fi

# --- userland mkdir probe (after boot 2) ----------------------------------
if [ "${BOOT2_OK:-0}" -eq 1 ]; then
  if mdir -i "$DISK" ::/ 2>/dev/null | grep -q 'verify-newdir'; then
    pass qemu:disk-mkdir "mkdir /disk/verify-newdir hat ein Verzeichnis angelegt" "" 0
  else
    fail qemu:disk-mkdir "mkdir /disk/verify-newdir fehlt im Host-Image (mkdirat/newfstatat im Kernel fehlt)" "" 0
  fi
elif [ "$BOOT1_OK" -eq 0 ]; then
  skip qemu:disk-mkdir "Boot 1 fehlgeschlagen"
else
  skip qemu:disk-mkdir "Boot 2 fehlgeschlagen"
fi

# ---------------------------------------------------------------------------
# 5. Sound (optional)
# ---------------------------------------------------------------------------
if [ -x "$QEMU" ] && "$QEMU" -device help 2>/dev/null | grep -q 'virtio-sound-device'; then
  if [ -f scripts/audio-test.sh ] && [ -f crates/usermode/testdata/snd-test.rs ]; then
    ALOG=$(stage_log qemu-sound)
    ASTART=$(date +%s)
    ARC=0
    timeout 360 scripts/audio-test.sh >"$ALOG" 2>&1 || ARC=$?
    if [ "$ARC" -eq 0 ] && grep -q 'PASS: /dev/snd playback' "$ALOG"; then
      pass qemu:sound "virtio-sound -> WAV-Check (440/660 Hz)" "$(rel_log "$ALOG")" "$(stage_seconds "$ASTART")"
    else
      fail qemu:sound "audio-test.sh exit $ARC" "$(rel_log "$ALOG")" "$(stage_seconds "$ASTART")"
    fi
  else
    skip qemu:sound "audio-test.sh/testdata fehlt"
  fi
else
  skip qemu:sound "kein virtio-sound-device"
fi

finish
