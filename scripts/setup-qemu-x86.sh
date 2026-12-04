#!/usr/bin/env bash
# Install a self-contained qemu-system-x86_64 + OVMF into tools/x86 (no root).
#
# The host does not need qemu or OVMF: packages are fetched from the Arch Linux
# mirrors and extracted into the repository. Missing shared libraries are
# resolved the same way, so a later `scripts/run-qemu-x86.sh` run only needs
# tools/x86/qemu.
#
# usage: scripts/setup-qemu-x86.sh [--force]
set -euo pipefail
cd "$(dirname "$0")/.."

MIRROR="${MIRROR:-https://geo.mirror.pkgbuild.com}"
API="${API:-https://archlinux.org/packages/search/json/?name=}"
WORK=.cache/setup-x86
TOOLS=tools/x86
FORCE=0
[ "${1:-}" = "--force" ] && FORCE=1

mkdir -p "$WORK/pkg" "$TOOLS/lib" "$TOOLS/qemu-data" "$TOOLS/firmware"

# Fetch an Arch package by name into $WORK/pkg/<name>/ and return its path.
fetch_pkg() {
    local name="$1" json repo file url archive
    json=$(curl -fsSL "${API}${name}") || { echo "setup-qemu-x86: unknown package $name" >&2; return 1; }
    read -r repo file < <(printf '%s' "$json" | python3 -c '
import json, sys
r = json.load(sys.stdin)["results"]
if not r:
    sys.exit("no results")
print(r[0]["repo"], r[0]["filename"])
')
    archive="$WORK/pkg/${name}.pkg.tar.zst"
    if [ "$FORCE" = 1 ] || [ ! -s "$archive" ]; then
        url="$MIRROR/$repo/os/x86_64/$file"
        echo "  -> $url" >&2
        curl -fsSL "$url" -o "$archive"
    fi
    rm -rf "$WORK/pkg/$name"
    mkdir -p "$WORK/pkg/$name"
    tar -xf "$archive" -C "$WORK/pkg/$name"
    echo "$WORK/pkg/$name"
}

# Copy all shared objects of an extracted package into tools/x86/lib.
copy_libs() {
    local root="$1"
    [ -d "$root/usr/lib" ] || return 0
    cp -a "$root/usr/lib/"*.so* "$TOOLS/lib/" 2>/dev/null || true
}

resolve_missing_libs() {
    local bin="$1" attempt soname pkg root
    for attempt in 1 2 3 4 5; do
        local missing
        missing=$(LD_LIBRARY_PATH="$TOOLS/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
            ldd "$bin" 2>/dev/null | awk '/not found/ { print $1 }' | sort -u)
        [ -z "$missing" ] && return 0
        echo "[libs] attempt $attempt: $(printf '%s ' $missing)" >&2
        while IFS= read -r soname; do
            [ -n "$soname" ] || continue
            case "$soname" in
                libcbor.so*) pkg=libcbor ;;
                libnuma.so*) pkg=numactl ;;
                liburing.so*) pkg=liburing ;;
                libseccomp.so*) pkg=libseccomp ;;
                libbpf.so*) pkg=libbpf ;;
                libelf.so*) pkg=libelf ;;
                libpng*.so*) pkg=libpng ;;
                libjpeg.so*) pkg=libjpeg-turbo ;;
                libsnappy.so*) pkg=snappy ;;
                liblzo2.so*) pkg=lzo ;;
                libgnutls.so*) pkg=gnutls ;;
                libudev.so*) pkg=systemd-libs ;;
                libfuse3.so*) pkg=fuse3 ;;
                libkeyutils.so*) pkg=keyutils ;;
                libpam.so*) pkg=pam ;;
                libsasl2.so*) pkg=libsasl ;;
                libglib-2.0.so*|libgio-2.0.so*|libgmodule-2.0.so*|libgobject-2.0.so*) pkg=glib2 ;;
                libpixman-1.so*) pkg=pixman ;;
                libzstd.so*) pkg=zstd ;;
                libz.so*) pkg=zlib ;;
                libgcc_s.so*) pkg=libgcc ;;
                libstdc++.so*) pkg=gcc-libs ;;
                libcapstone.so*) pkg=capstone ;;
                libfdt.so*) pkg=dtc ;;
                libslirp.so*) pkg=libslirp ;;
                libxdp.so*) pkg=libxdp ;;
                libaio.so*) pkg=libaio ;;
                libvdeplug.so*) pkg=vde2 ;;
                libdaxctl.so*|libndctl.so*) pkg=ndctl ;;
                librdmacm.so*|libibverbs.so*) pkg=rdma-core ;;
                *) echo "setup-qemu-x86: no package mapping for $soname" >&2; pkg="" ;;
            esac
            [ -n "$pkg" ] || continue
            root=$(fetch_pkg "$pkg")
            copy_libs "$root"
        done <<<"$missing"
    done
    echo "setup-qemu-x86: unresolved libraries remain:" >&2
    LD_LIBRARY_PATH="$TOOLS/lib" ldd "$bin" 2>/dev/null | awk '/not found/' >&2
    return 1
}

echo "[1/4] qemu-system-x86"
QEMU_PKG=$(fetch_pkg qemu-system-x86)
cp "$QEMU_PKG/usr/bin/qemu-system-x86_64" "$TOOLS/qemu-system-x86_64"

echo "[2/4] qemu data + firmware ROMs"
COMMON_PKG=$(fetch_pkg qemu-common)
cp -a "$COMMON_PKG/usr/share/qemu/." "$TOOLS/qemu-data/"
X86FW_PKG=$(fetch_pkg qemu-system-x86-firmware)
cp -a "$X86FW_PKG/usr/share/qemu/." "$TOOLS/qemu-data/" 2>/dev/null || true
SEABIOS_PKG=$(fetch_pkg seabios)
cp -a "$SEABIOS_PKG/usr/share/qemu/." "$TOOLS/qemu-data/" 2>/dev/null || true

echo "[3/4] OVMF (x86_64, 4 MiB pflash)"
OVMF_PKG=$(fetch_pkg edk2-ovmf)
cp "$OVMF_PKG/usr/share/edk2/x64/OVMF_CODE.4m.fd" "$TOOLS/firmware/OVMF_CODE.fd"
cp "$OVMF_PKG/usr/share/edk2/x64/OVMF_VARS.4m.fd" "$TOOLS/firmware/OVMF_VARS.fd"

echo "[4/4] shared libraries"
# Reuse the libraries the aarch64 setup already extracted (same Arch QEMU
# build), then fetch whatever is still missing for the x86 binary.
if [ -d tools/lib ]; then
    cp -a tools/lib/*.so* "$TOOLS/lib/" 2>/dev/null || true
fi
resolve_missing_libs "$TOOLS/qemu-system-x86_64"

cat > "$TOOLS/qemu" <<'WRAP'
#!/bin/bash
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export LD_LIBRARY_PATH="$HERE/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
exec "$HERE/qemu-system-x86_64" -L "$HERE/qemu-data" "$@"
WRAP
chmod +x "$TOOLS/qemu"

echo "ok: $("$TOOLS/qemu" --version | head -1)"
echo "ok: OVMF $(stat -c%s "$TOOLS/firmware/OVMF_CODE.fd") bytes CODE, $(stat -c%s "$TOOLS/firmware/OVMF_VARS.fd") bytes VARS"
