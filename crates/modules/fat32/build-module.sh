#!/bin/sh
# Build fat32.ko: a relocatable AArch64 ELF module (ET_REL).
#
# The crate is compiled as a staticlib for aarch64-unknown-none, the archive
# members are re-linked with `-r` (not into a shared object) and debug/LLVM
# bitcode sections are stripped. The result is loaded by `rkos-module-loader`.
#
# usage: ./build-module.sh [output.ko]
set -eu

HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
ROOT=$(CDPATH= cd -- "$HERE/../../.." && pwd)
OUT=${1:-"$ROOT/build/modules/fat32.ko"}
TARGET=aarch64-unknown-none

export PATH="$HOME/.cargo/bin:$PATH"
cd "$HERE"

echo "fat32: building staticlib ($TARGET)"
cargo rustc --target "$TARGET" --release --crate-type staticlib >/dev/null

ARCHIVE="target/$TARGET/release/librkos_fs_fat32.a"
[ -f "$ARCHIVE" ] || { echo "missing $ARCHIVE" >&2; exit 1; }

TMP="$HERE/.fat32-link"
rm -rf "$TMP"
mkdir -p "$TMP"
trap 'rm -rf "$TMP"' EXIT HUP INT TERM

( cd "$TMP" && ar x "$HERE/$ARCHIVE" )

RUST_LLD=$(find "$HOME/.rustup/toolchains" -name rust-lld 2>/dev/null | head -n 1)
[ -n "$RUST_LLD" ] || { echo "rust-lld not found" >&2; exit 1; }

mkdir -p "$(dirname "$OUT")"
( cd "$TMP" && "$RUST_LLD" -flavor gnu -r --gc-sections -u rkos_module_header \
    --oformat=elf64-littleaarch64 -o "$OUT" ./*.o )

# Keep the module small: drop debug info and LLVM bitcode, keep symbols and
# relocations required by the loader.
if command -v llvm-strip >/dev/null 2>&1; then
    llvm-strip --strip-debug "$OUT"
fi
if command -v llvm-objcopy >/dev/null 2>&1; then
    llvm-objcopy --remove-section=.llvmbc --remove-section=.llvmcmd \
        --remove-section=.comment "$OUT" 2>/dev/null || true
fi

printf 'fat32: %s (%s bytes, ' "$OUT" "$(wc -c <"$OUT" | tr -d ' ')"
readelf -h "$OUT" | awk '/Type:/ {print $2 ", " $3 ")"}'
readelf -s "$OUT" | grep -q rkos_module_header || {
    echo "fat32: missing rkos_module_header" >&2
    exit 1
}
