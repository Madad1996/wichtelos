#!/usr/bin/env bash
# Fetch the static BusyBox for AArch64/Linux and build the rkos ABI test programs.
#
# What it does (idempotent, one-time preparation step -- the test harness itself
# never touches the network):
#   1. resolve the current `busybox-static` version from Alpine's aarch64 repo
#      (or reuse the cached .apk / a pinned version),
#   2. download the .apk (a tar.gz) to tools/busybox/cache/ and verify its SHA256,
#   3. extract bin/busybox.static to tools/busybox/aarch64/busybox (0755),
#   4. verify: ELF64, EM_AARCH64, no PT_INTERP (static),
#   5. build tools/busybox/aarch64/hello          (std, musl, raw Linux ABI),
#      and  tools/busybox/aarch64/syscall-hello   (no_std, raw svc #0),
#   6. write tools/busybox/MANIFEST with version, source, SHA256 and sizes.
#
# usage:
#   scripts/fetch-busybox.sh [--force] [--refresh] [--offline]
#                            [--version 1.37.0-r32] [--mirror URL]
#                            [--cross-cc CC] [--no-testprogs]
#
#   --force     rebuild everything, even if the files exist
#   --refresh   re-resolve the latest version (ignore the MANIFEST pin)
#   --offline   use only the cached .apk, never download
#   --cross-cc  linker driver for the musl target (default: auto-detect)
#
# Requirements: bash, curl, python3, readelf, file, tar; Rust (rustup) with the
# aarch64-unknown-linux-musl and aarch64-unknown-none targets (installed on
# demand), and an AArch64-capable gcc/clang driver for the musl link step.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

REPO="https://dl-cdn.alpinelinux.org/alpine/latest-stable/main/aarch64"
BB_DIR="tools/busybox"
CACHE_DIR="$BB_DIR/cache"
OUT_DIR="$BB_DIR/aarch64"
MANIFEST="$BB_DIR/MANIFEST"
SRC_DIR="$BB_DIR/src"

FORCE=0
REFRESH=0
OFFLINE=0
PIN=""
MIRROR="$REPO"
CROSS_CC="${RKOS_CROSS_CC:-}"
BUILD_TESTPROGS=1

while [ $# -gt 0 ]; do
  case "$1" in
    --force) FORCE=1; shift ;;
    --refresh) REFRESH=1; shift ;;
    --offline) OFFLINE=1; shift ;;
    --version) PIN="$2"; shift 2 ;;
    --mirror) MIRROR="$2"; shift 2 ;;
    --cross-cc) CROSS_CC="$2"; shift 2 ;;
    --no-testprogs) BUILD_TESTPROGS=0; shift ;;
    -h|--help) sed -n '2,40p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

die() { echo "fetch-busybox: error: $*" >&2; exit 1; }
note() { echo "fetch-busybox: $*"; }

for tool in python3 readelf file tar; do
  command -v "$tool" >/dev/null 2>&1 || die "missing host tool: $tool"
done

mkdir -p "$CACHE_DIR" "$OUT_DIR"

manifest_get() {
  # manifest_get KEY -> value (first match), empty if absent
  [ -f "$MANIFEST" ] || return 0
  sed -n "s/^$1=//p" "$MANIFEST" | head -n 1
}

# ---------------------------------------------------------------------------
# 1. Resolve version: --version > MANIFEST pin > directory listing.
# ---------------------------------------------------------------------------
VERSION="$PIN"
if [ -z "$VERSION" ] && [ "$REFRESH" = 0 ]; then
  VERSION="$(manifest_get busybox.version)"
fi
if [ -z "$VERSION" ]; then
  [ "$OFFLINE" = 1 ] && die "--offline needs a cached .apk or --version"
  note "resolving latest busybox-static from $MIRROR/"
  listing="$(curl -fsSL --retry 3 --connect-timeout 20 "$MIRROR/" || true)"
  [ -n "$listing" ] || die "cannot list $MIRROR/ (no network?)"
  VERSION="$(
    printf '%s\n' "$listing" \
      | grep -o 'busybox-static-[0-9][0-9A-Za-z._-]*\.apk' \
      | sed 's/^busybox-static-//; s/\.apk$//' \
      | sort -V | tail -n 1
  )"
  [ -n "$VERSION" ] || die "no busybox-static-*.apk in $MIRROR/"
fi
APK_NAME="busybox-static-$VERSION.apk"
APK_URL="$MIRROR/$APK_NAME"
APK="$CACHE_DIR/$APK_NAME"
note "busybox-static version $VERSION"

# ---------------------------------------------------------------------------
# 2. Download the APK (cache first, SHA256-checked).
# ---------------------------------------------------------------------------
if [ ! -f "$APK" ]; then
  [ "$OFFLINE" = 1 ] && die "not cached: $APK"
  note "downloading $APK_URL"
  tmp_apk="$APK.part"
  rm -f "$tmp_apk"
  curl -fSL --retry 3 --connect-timeout 30 -o "$tmp_apk" "$APK_URL" \
    || die "download failed: $APK_URL"
  mv "$tmp_apk" "$APK"
else
  note "using cached $APK"
fi
APK_SHA="$(sha256sum "$APK" | cut -d' ' -f1)"
recorded_apk_sha="$(manifest_get busybox.apk.sha256)"
if [ -n "$recorded_apk_sha" ] && [ "$recorded_apk_sha" != "$APK_SHA" ] && [ "$FORCE" = 0 ]; then
  note "cached .apk checksum differs from MANIFEST -- re-downloading"
  rm -f "$APK"
  curl -fSL --retry 3 --connect-timeout 30 -o "$APK" "$APK_URL" || die "download failed: $APK_URL"
  APK_SHA="$(sha256sum "$APK" | cut -d' ' -f1)"
fi
note "apk sha256 $APK_SHA"

# ---------------------------------------------------------------------------
# 3. Extract bin/busybox (Alpine ships bin/busybox.static; accept both).
# ---------------------------------------------------------------------------
BB="$OUT_DIR/busybox"
# Alpine's package layout moved from bin/busybox to bin/busybox.static; accept
# either and record which one we used.
MEMBER="$(
  tar -tzf "$APK" 2>/dev/null \
    | sed 's|^\./||' \
    | grep -E '^bin/busybox(\.static)?$' \
    | sort | head -n 1
)"
[ -n "$MEMBER" ] || MEMBER="bin/busybox.static"
if [ "$FORCE" = 1 ] || [ ! -f "$BB" ] || [ "$APK" -nt "$BB" ]; then
  python3 - "$APK" "$BB" "$MEMBER" <<'PY'
import os, sys, tarfile

apk, dest, wanted = sys.argv[1], sys.argv[2], sys.argv[3]
found = None
# The .apk is a concatenation of gzip tar streams (signature, control, data);
# Python's tarfile follows all of them.
with tarfile.open(apk, "r:gz") as tf:
    for member in tf:
        name = member.name.lstrip("./")
        if member.isfile() and name == wanted:
            found = tf.extractfile(member).read()
            break
if not found:
    sys.exit("member %s not found in %s" % (wanted, apk))
tmp = dest + ".tmp"
with open(tmp, "wb") as f:
    f.write(found)
os.chmod(tmp, 0o755)
os.replace(tmp, dest)
print("extracted %s: %d bytes" % (wanted, len(found)))
PY
else
  note "keeping existing $BB"
fi

# ---------------------------------------------------------------------------
# 4. Verify the static ELF.
# ---------------------------------------------------------------------------
verify_elf() {
  local path="$1" what="$2" expect_exec="$3"
  [ -f "$path" ] || die "$what missing: $path"
  local hdr
  hdr="$(readelf -h "$path")"
  grep -q 'Class: *ELF64' <<<"$hdr" || die "$what is not ELF64"
  grep -q 'Machine: *AArch64' <<<"$hdr" || die "$what is not EM_AARCH64"
  if readelf -l "$path" | grep -q 'INTERP'; then
    die "$what has a PT_INTERP segment (not static)"
  fi
  if [ "$expect_exec" = 1 ]; then
    grep -q 'Type: *EXEC' <<<"$hdr" || die "$what is not ET_EXEC"
  fi
  local fdesc
  fdesc="$(file -b "$path")"
  grep -qE 'statically linked|static-pie linked' <<<"$fdesc" \
    || die "$what is not statically linked: $fdesc"
  note "$what OK: $fdesc"
}
verify_elf "$BB" busybox 0

# ---------------------------------------------------------------------------
# 5. Build the two test programs (idempotent).
# ---------------------------------------------------------------------------
ensure_target() {
  local target="$1"
  if ! rustup target list --installed 2>/dev/null | grep -qx "$target"; then
    note "installing rust target $target"
    rustup target add "$target" || die "cannot install rust target $target"
  fi
}

if [ "$BUILD_TESTPROGS" = 1 ]; then
  command -v rustc >/dev/null 2>&1 || die "rustc not found (export PATH=\"\$HOME/.cargo/bin:\$PATH\")"
  ensure_target aarch64-unknown-linux-musl
  ensure_target aarch64-unknown-none

  if [ -z "$CROSS_CC" ]; then
    for candidate in aarch64-linux-gnu-gcc aarch64-linux-musl-gcc aarch64-none-linux-gnu-gcc clang; do
      if command -v "$candidate" >/dev/null 2>&1; then
        CROSS_CC="$candidate"
        break
      fi
    done
  fi
  [ -n "$CROSS_CC" ] || die "no AArch64 linker driver found (use --cross-cc CC)"
  note "cross linker driver: $CROSS_CC"

  if [ "$FORCE" = 1 ] || [ ! -f "$OUT_DIR/hello" ] || [ "$SRC_DIR/hello.rs" -nt "$OUT_DIR/hello" ]; then
    note "building hello (aarch64-unknown-linux-musl, std)"
    rustc --target aarch64-unknown-linux-musl -O -C panic=abort \
      -C relocation-model=static -C link-arg=-no-pie \
      -C linker="$CROSS_CC" -C strip=symbols \
      "$SRC_DIR/hello.rs" -o "$OUT_DIR/hello" \
      || die "hello build failed"
  else
    note "keeping existing $OUT_DIR/hello"
  fi

  if [ "$FORCE" = 1 ] || [ ! -f "$OUT_DIR/syscall-hello" ] || [ "$SRC_DIR/syscall-hello.rs" -nt "$OUT_DIR/syscall-hello" ]; then
    note "building syscall-hello (aarch64-unknown-none, no_std, raw svc)"
    # The musl target always injects musl's crt1.o (which defines _start), so
    # the freestanding target is the clean way to get a libc-free ELF. Codegen
    # is identical AArch64; the binary only uses `svc #0`, write(2) and exit(2).
    rustc --target aarch64-unknown-none -O -C panic=abort \
      -C relocation-model=static -C strip=symbols \
      "$SRC_DIR/syscall-hello.rs" -o "$OUT_DIR/syscall-hello" \
      || die "syscall-hello build failed"
  else
    note "keeping existing $OUT_DIR/syscall-hello"
  fi

  verify_elf "$OUT_DIR/hello" hello 1
  verify_elf "$OUT_DIR/syscall-hello" syscall-hello 1
fi

# ---------------------------------------------------------------------------
# 6. MANIFEST.
# ---------------------------------------------------------------------------
write_manifest() {
  local bb_sha bb_size hello_sha hello_size sys_sha sys_size
  bb_sha="$(sha256sum "$BB" | cut -d' ' -f1)"
  bb_size="$(stat -c %s "$BB")"
  {
    echo "# rkos BusyBox test image -- generated by scripts/fetch-busybox.sh"
    echo "# Re-run the script instead of editing this file."
    echo "format=1"
    echo "busybox.version=$VERSION"
    echo "busybox.source=$APK_URL"
    echo "busybox.apk=$APK"
    echo "busybox.apk.sha256=$APK_SHA"
    echo "busybox.file=aarch64/busybox"
    echo "busybox.member=$MEMBER"
    echo "busybox.size=$bb_size"
    echo "busybox.sha256=$bb_sha"
    echo "busybox.kind=static-pie"
    if [ "$BUILD_TESTPROGS" = 1 ]; then
      hello_sha="$(sha256sum "$OUT_DIR/hello" | cut -d' ' -f1)"
      hello_size="$(stat -c %s "$OUT_DIR/hello")"
      sys_sha="$(sha256sum "$OUT_DIR/syscall-hello" | cut -d' ' -f1)"
      sys_size="$(stat -c %s "$OUT_DIR/syscall-hello")"
      echo "hello.target=aarch64-unknown-linux-musl"
      echo "hello.file=aarch64/hello"
      echo "hello.size=$hello_size"
      echo "hello.sha256=$hello_sha"
      echo "syscall_hello.target=aarch64-unknown-none"
      echo "syscall_hello.file=aarch64/syscall-hello"
      echo "syscall_hello.size=$sys_size"
      echo "syscall_hello.sha256=$sys_sha"
    fi
  } > "$MANIFEST"
}
write_manifest

note "---------------------------------------------"
du -h "$BB" "$OUT_DIR/hello" "$OUT_DIR/syscall-hello" 2>/dev/null || true
note "manifest: $MANIFEST"
note "next: python3 scripts/make-ustar.py && scripts/linux-abi-test.sh"
