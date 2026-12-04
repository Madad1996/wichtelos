#!/usr/bin/env bash
# Installs a self-contained qemu-system-aarch64 + EDK2 AArch64 firmware into ./tools
# from the Arch Linux package mirrors. No root required.
set -euo pipefail
cd "$(dirname "$0")/.."
MIRROR="${MIRROR:-https://geo.mirror.pkgbuild.com}"
WORK=.cache/setup
TOOLS=tools
mkdir -p "$WORK" "$TOOLS/lib" "$TOOLS/qemu-data" "$TOOLS/firmware"

fetch() { # url dest
  [ -s "$2" ] && return 0
  echo "  -> $1"
  curl -fsSL "$1" -o "$2"
}

extract() { # pkg dest
  rm -rf "$2_tmp"; mkdir -p "$2_tmp"
  tar -xf "$1" -C "$2_tmp"
}

echo "[1/4] qemu-system-aarch64"
fetch "$MIRROR/extra/os/x86_64/qemu-system-aarch64-11.1.4-1-x86_64.pkg.tar.zst" "$WORK/qemu-system-aarch64.pkg.tar.zst"
rm -rf "$WORK/qemu"; mkdir -p "$WORK/qemu"
tar -xf "$WORK/qemu-system-aarch64.pkg.tar.zst" -C "$WORK/qemu"
cp "$WORK/qemu/usr/bin/qemu-system-aarch64" "$TOOLS/qemu-system-aarch64"

echo "[2/4] qemu-common (firmware ROMs, keymaps)"
fetch "$MIRROR/extra/os/x86_64/qemu-common-11.1.3-1-x86_64.pkg.tar.zst" "$WORK/qemu-common.pkg.tar.zst"
rm -rf "$WORK/qemu-common"; mkdir -p "$WORK/qemu-common"
tar -xf "$WORK/qemu-common.pkg.tar.zst" -C "$WORK/qemu-common"
cp -a "$WORK/qemu-common/usr/share/qemu/." "$TOOLS/qemu-data/"

echo "[3/4] shared libraries"
for spec in \
  "core/os/x86_64/libaio-0.3.113-5-x86_64.pkg.tar.zst" \
  "extra/os/x86_64/capstone-5.0.9-1-x86_64.pkg.tar.zst" \
  "extra/os/x86_64/ndctl-85-1-x86_64.pkg.tar.zst" \
  "extra/os/x86_64/dtc-1:1.8.1-1-x86_64.pkg.tar.zst" \
  "extra/os/x86_64/rdma-core-66.0-1-x86_64.pkg.tar.zst" \
  "extra/os/x86_64/libslirp-4.9.7-1-x86_64.pkg.tar.zst" \
  "extra/os/x86_64/vde2-2.3.3-10-x86_64.pkg.tar.zst" \
  "extra/os/x86_64/libxdp-1.6.3-2-x86_64.pkg.tar.zst" ; do
  name="$(basename "$spec")"
  fetch "$MIRROR/$spec" "$WORK/$name"
  rm -rf "$WORK/lib"; mkdir -p "$WORK/lib"
  tar -xf "$WORK/$name" -C "$WORK/lib"
  cp -a "$WORK/lib/usr/lib/." "$TOOLS/lib/" 2>/dev/null || true
done

echo "[4/4] EDK2 AArch64 firmware"
fetch "$MIRROR/extra/os/x86_64/edk2-aarch64-202611-1-any.pkg.tar.zst" "$WORK/edk2-aarch64.pkg.tar.zst"
rm -rf "$WORK/edk2"; mkdir -p "$WORK/edk2"
tar -xf "$WORK/edk2-aarch64.pkg.tar.zst" -C "$WORK/edk2"
# keep only the first 8 MiB of each 64 MiB pflash image (rest is 0xFF)
for f in QEMU_EFI QEMU_VARS; do
  src="$WORK/edk2/usr/share/edk2/aarch64/$f.fd"
  dst="$TOOLS/firmware/$([ "$f" = QEMU_EFI ] && echo AAVMF_CODE.fd || echo AAVMF_VARS.fd)"
  dd if="$src" of="$dst" bs=1M conv=sparse status=none
done

cat > "$TOOLS/qemu" <<'WRAP'
#!/bin/bash
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export LD_LIBRARY_PATH="$HERE/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
exec "$HERE/qemu-system-aarch64" -L "$HERE/qemu-data" "$@"
WRAP
chmod +x "$TOOLS/qemu"
echo "ok: $("$TOOLS/qemu" --version | head -1)"
