#!/usr/bin/env bash
# Build the Rust standard library for the rkos target (`aarch64-rkos`).
#
# The rkos std port is an overlay over the `rust-src` component:
#
#   1. a private, hard-linked copy of the nightly toolchain lives in
#      `std-port/toolchain/` (so we never touch the user's rustup install),
#   2. `<sysroot>/lib/rustlib/src/rust/library` is replaced by a symlink to
#      `std-port/rust/library` (a fresh copy of rust-src with our patches),
#   3. `crates/rkos-sys` is vendored into that library tree as `rkos-sys` and
#      added as a `std` dependency,
#   4. `std-port/patches/std/` (paths mirror `library/std/src/`) is copied over,
#   5. a minimal `std` probe binary is built with
#      `-Z build-std=std,panic_abort --target std-port/targets/aarch64-rkos.json`.
#
# A green probe build means: core/alloc/std/panic_abort compile for rkos, the
# PAL links, and the resulting ELF has the expected layout.
#
# usage: scripts/build-std.sh [--probe|--core|--clean]
#   --probe  full overlay (default)
#   --core   only the std-core workstream's PAL (no fs/time/net/thread)
#   --clean  remove the patched source tree, target dir and toolchain copy
set -euo pipefail
cd "$(dirname "$0")/.."
# Serialize with the other heavy builds (scripts/lib/build-lock.sh, reentrant).
. scripts/lib/build-lock.sh
rkos_build_lock

export PATH="$HOME/.cargo/bin:$PATH"

MODE="${1:-}"
ROOT="$(pwd)"
STD_DIR="$ROOT/std-port"
LIB="$STD_DIR/rust/library"
TC="$STD_DIR/toolchain"
TARGET="$STD_DIR/targets/aarch64-rkos.json"
PROBE="$STD_DIR/probe/Cargo.toml"
TARGET_DIR="$STD_DIR/target"
TOOLCHAIN_CHANNEL="${RKOS_STD_TOOLCHAIN:-nightly}"
PATCH_DIR="$STD_DIR/patches/std"

log() { printf '==> %s\n' "$*"; }
die() { printf 'build-std: %s\n' "$*" >&2; exit 1; }

if [ "$MODE" = "--core" ]; then
  PATCH_DIR="$STD_DIR/patches-core"
elif [ "$MODE" = "--clean" ]; then
  rm -rf "$STD_DIR/rust" "$TARGET_DIR" "$TC"
  log "removed std-port/rust, std-port/target and std-port/toolchain"
  exit 0
elif [ -n "$MODE" ] && [ "$MODE" != "--probe" ]; then
  die "unknown mode '$MODE' (use --probe, --core or --clean)"
fi

command -v rustup >/dev/null || die "rustup not found (needed for $TOOLCHAIN_CHANNEL + rust-src)"
[ -f "$TARGET" ] || die "missing target spec $TARGET"
[ -f "$PROBE" ] || die "missing probe manifest $PROBE"
[ -d "$PATCH_DIR" ] || die "missing patch tree $PATCH_DIR"

# ---------------------------------------------------------------------------
# 1. Ensure the nightly toolchain with rust-src is installed.
# ---------------------------------------------------------------------------
SYSROOT="$(rustc +"$TOOLCHAIN_CHANNEL" --print sysroot 2>/dev/null || true)"
if [ -z "$SYSROOT" ] || [ ! -d "$SYSROOT/lib/rustlib/src/rust/library" ]; then
  log "installing $TOOLCHAIN_CHANNEL + rust-src (one-time, several hundred MiB)"
  rustup toolchain install "$TOOLCHAIN_CHANNEL" --profile minimal --component rust-src
  SYSROOT="$(rustc +"$TOOLCHAIN_CHANNEL" --print sysroot)"
fi
[ -d "$SYSROOT/lib/rustlib/src/rust/library" ] || die "$TOOLCHAIN_CHANNEL rust-src missing"
TOOLCHAIN_VERSION="$(rustc +"$TOOLCHAIN_CHANNEL" -vV | sed -n 1p)"

# ---------------------------------------------------------------------------
# 2. Private toolchain copy (hard links, same filesystem => instant).
# ---------------------------------------------------------------------------
STAMP="$TC/.rkos-nightly"
if [ ! -x "$TC/bin/rustc" ] || [ "$(cat "$STAMP" 2>/dev/null || true)" != "$TOOLCHAIN_VERSION" ]; then
  log "creating private toolchain copy at std-port/toolchain ($TOOLCHAIN_VERSION)"
  rm -rf "$TC"
  cp -al "$SYSROOT" "$TC" || die "hard-link copy of the toolchain failed"
  printf '%s\n' "$TOOLCHAIN_VERSION" > "$STAMP"
fi

# ---------------------------------------------------------------------------
# 3. Patched standard library source (restaged only when inputs change).
# ---------------------------------------------------------------------------
PATCH_HASH="$(find "$STD_DIR/patches" "$STD_DIR/patches-core" "$ROOT/crates/rkos-sys/src" \
  -type f -print0 2>/dev/null | sort -z | xargs -0 sha256sum | sha256sum | cut -d' ' -f1)"
HASH_STAMP="$STD_DIR/rust/.rkos-patch-hash"
NEED_STAGE=1
if [ -f "$HASH_STAMP" ] && [ "$(cat "$HASH_STAMP" 2>/dev/null || true)" = "$PATCH_HASH $TOOLCHAIN_VERSION" ] \
   && [ -d "$LIB/std/src/sys/pal/rkos" ]; then
  NEED_STAGE=0
fi

if [ "$NEED_STAGE" = 1 ]; then
  log "staging rust-src library -> std-port/rust/library"
  rm -rf "$STD_DIR/rust"
  mkdir -p "$STD_DIR/rust"
  cp -a "$SYSROOT/lib/rustlib/src/rust/library" "$LIB"

  # 3a. Vendor rkos-sys into the std build graph (path dependency of std).
  mkdir -p "$LIB/rkos-sys"
  ( cd "$ROOT/crates/rkos-sys" && tar -cf - --exclude=target . ) | ( cd "$LIB/rkos-sys" && tar -xf - )
  # The vendored copy belongs to the `library` workspace and needs the
  # `rustc-std-workspace-core` shim so `core` resolves through build-std (the
  # same mechanism hashbrown/libc use with `rustc-dep-of-std`).
  sed -i '/^\[workspace\]$/d' "$LIB/rkos-sys/Cargo.toml"
  python3 - "$LIB" <<'PY'
import sys
lib = sys.argv[1]
man = f"{lib}/rkos-sys/Cargo.toml"
s = open(man).read()
if "rustc-dep-of-std" not in s:
    s = s.replace("[features]\ndefault = []",
                  "[dependencies]\ncore = { version = \"1.0.0\", optional = true, package = \"rustc-std-workspace-core\" }\n\n[features]\ndefault = []\nrustc-dep-of-std = [\"core\"]")
    open(man, "w").write(s)
ws = f"{lib}/Cargo.toml"
s = open(ws).read()
if '"rkos-sys"' not in s:
    s = s.replace('members = [\n  "std",', 'members = [\n  "rkos-sys",\n  "std",')
    open(ws, "w").write(s)
PY
  if ! grep -q '^\[dependencies\.rkos-sys\]' "$LIB/std/Cargo.toml"; then
    cat >> "$LIB/std/Cargo.toml" <<'EOF2'

# rkos std PAL: raw syscall wrappers (added by scripts/build-std.sh).
[dependencies.rkos-sys]
path = "../rkos-sys"
features = ["rustc-dep-of-std"]
EOF2
  fi

  # 3b. Apply the PAL overlay. Patch paths mirror `library/std/src/`:
  # `std-port/patches/std/sys/pal/rkos/` -> `library/std/src/sys/pal/rkos/`.
  # Do not preserve timestamps: cargo must notice the changed sources.
  log "applying ${PATCH_DIR#$ROOT/}"
  cp -a --no-preserve=timestamps "$PATCH_DIR/." "$LIB/std/src/"

  printf '%s %s\n' "$PATCH_HASH" "$TOOLCHAIN_VERSION" > "$HASH_STAMP"
else
  log "std source unchanged (patches + toolchain cached)"
fi

# 3c. Point the private sysroot at the patched tree (every run; cheap).
rm -rf "$TC/lib/rustlib/src/rust/library"
ln -s "$LIB" "$TC/lib/rustlib/src/rust/library"

# ---------------------------------------------------------------------------
# 4. Build std (via the probe) for aarch64-rkos.
# ---------------------------------------------------------------------------
log "building std + probe for aarch64-rkos"
RUSTC="$TC/bin/rustc" \
CARGO_TARGET_DIR="$TARGET_DIR" \
"$TC/bin/cargo" rustc \
  --manifest-path "$PROBE" \
  --release \
  -Z json-target-spec \
  -Z build-std=std,panic_abort \
  -Z build-std-features=compiler-builtins-mem \
  --target "$TARGET" \
  -- \
  -C link-arg=-Tlink.ld \
  -C link-arg=--entry=_start \
  -C link-arg=-zmax-page-size=4096 \
  -C link-arg=--no-rosegment \
  -C link-arg=--build-id=none

PROBE_ELF="$TARGET_DIR/aarch64-rkos/release/std-probe"
[ -f "$PROBE_ELF" ] || die "probe ELF missing: $PROBE_ELF"
log "std probe: $PROBE_ELF ($(wc -c < "$PROBE_ELF") bytes)"
log "files provided by the rkos PAL:"
( cd "$LIB/std/src/sys/pal/rkos" && find . -name '*.rs' | sort | sed 's/^/    /' )
