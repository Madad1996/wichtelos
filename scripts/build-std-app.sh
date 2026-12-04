#!/usr/bin/env bash
# Build one app crate against the rkos std PAL (`aarch64-rkos` + `-Z build-std`).
#
# Requires `scripts/build-std.sh` to have staged the patched toolchain/sysroot
# once (`std-port/toolchain`, `std-port/rust/library`).
#
# usage: scripts/build-std-app.sh <manifest-path> [extra cargo args...]
#   e.g. scripts/build-std-app.sh crates/apps/std-hello/Cargo.toml --features std
set -euo pipefail
cd "$(dirname "$0")/.."
# Serialize with the other heavy builds (scripts/lib/build-lock.sh, reentrant).
. scripts/lib/build-lock.sh
rkos_build_lock

export PATH="$HOME/.cargo/bin:$PATH"

MANIFEST="${1:?usage: build-std-app.sh <manifest-path> [cargo args...]}"
shift || true
T="$PWD/std-port/toolchain"
TARGET="$PWD/std-port/targets/aarch64-rkos.json"
TARGET_DIR="$PWD/std-port/target"
[ -x "$T/bin/rustc" ] || { echo "build-std-app: run scripts/build-std.sh first" >&2; exit 1; }

RUSTC="$T/bin/rustc" \
CARGO_TARGET_DIR="$TARGET_DIR" \
"$T/bin/cargo" rustc \
  --manifest-path "$MANIFEST" \
  --release \
  -Z json-target-spec \
  -Z build-std=std,panic_abort \
  -Z build-std-features=compiler-builtins-mem \
  --target "$TARGET" \
  "$@" \
  -- \
  -C link-arg=-Tapp.ld \
  -C link-arg=--entry=_start \
  -C link-arg=-zmax-page-size=4096 \
  -C link-arg=--no-rosegment \
  -C link-arg=--build-id=none
