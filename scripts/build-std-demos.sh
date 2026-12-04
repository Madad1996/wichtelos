#!/usr/bin/env bash
# Build the `std` demo binaries for `aarch64-rkos` (phase D time/process plus
# the canonical std-hello app used as the child).
#
# Requires the patched sysroot from scripts/build-std.sh (std-port/toolchain
# plus std-port/rust/library). Outputs:
#   build/std/std-hello.elf       canonical app from crates/apps/std-hello
#   build/std/std-time-demo.elf   phase-D QEMU proof (Instant/SystemTime/Command)
#
# Optional phase demos (std-thread, std-fs) are built when their crate and
# build metadata are present; a failure there is reported but does not block
# the phase-D artifacts.
#
# usage: scripts/build-std-demos.sh [--skip-std]
set -euo pipefail
cd "$(dirname "$0")/.."
# Serialize with the other heavy builds (scripts/lib/build-lock.sh, reentrant).
. scripts/lib/build-lock.sh
rkos_build_lock

export PATH="$HOME/.cargo/bin:$PATH"

TC=std-port/toolchain
TARGET_DIR=std-port/target
OUT=build/std

if [ "${1:-}" != "--skip-std" ]; then
  [ -x "$TC/bin/cargo" ] || scripts/build-std.sh
fi
[ -x "$TC/bin/cargo" ] || { echo "missing $TC (run scripts/build-std.sh first)" >&2; exit 1; }

mkdir -p "$OUT"

# Canonical small std program (also used by scripts/build-apps.sh as
# /apps/std-hello.elf).
echo "== building std-hello (std app) =="
scripts/build-std-app.sh crates/apps/std-hello/Cargo.toml --features std
cp "$TARGET_DIR/aarch64-rkos/release/std-hello" "$OUT/std-hello.elf"
chmod 0755 "$OUT/std-hello.elf"
echo "   -> $OUT/std-hello.elf ($(wc -c < "$OUT/std-hello.elf") bytes)"

echo "== building std-time-demo (std) =="
scripts/build-std-app.sh std-port/demos/std-time-demo/Cargo.toml
cp "$TARGET_DIR/aarch64-rkos/release/std-time-demo" "$OUT/std-time-demo.elf"
chmod 0755 "$OUT/std-time-demo.elf"
echo "   -> $OUT/std-time-demo.elf ($(wc -c < "$OUT/std-time-demo.elf") bytes)"

# Optional demos owned by the parallel std-thread/std-fs workstreams.
for demo in std-thread-demo std-fs-demo; do
  [ -f "std-port/demos/$demo/Cargo.toml" ] || continue
  [ -f "std-port/demos/$demo/app.ld" ] || continue
  echo "== building $demo (optional) =="
  if scripts/build-std-app.sh "std-port/demos/$demo/Cargo.toml"; then
    cp "$TARGET_DIR/aarch64-rkos/release/${demo#std-}" "$OUT/$demo.elf" 2>/dev/null || true
  else
    echo "note: $demo did not build (parallel workstream); continuing" >&2
  fi
done
