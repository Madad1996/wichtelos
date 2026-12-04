#!/usr/bin/env bash
# Build a bootable rkos release ESP for QEMU and UTM (macOS Apple Silicon).
#
# Produces:
#   dist/rkos-esp.img          64 MiB FAT32, label RKOS
#   dist/rkos-esp.img.sha256   SHA256 of the image
#   dist/MANIFEST.txt          version, commit, sizes, hashes, contents
#
# The image contains:
#   \EFI\BOOT\BOOTAA64.EFI     UEFI bootloader
#   \EFI\BOOT\rkos-kernel.elf  kernel-boot (default Desktop feature set)
#   \EFI\BOOT\system.rkos      RKPK System-Paket
#   \EFI\BOOT\README.TXT       short boot hints
#
# usage: scripts/make-release-image.sh [--clean]
#
# The build is idempotent; --clean removes only generated release artifacts.
set -euo pipefail
cd "$(dirname "$0")/.."

# Alle Agenten teilen sich Workspace und Cargo-Targets: ein globaler Build-Lock
# serialisiert die schweren Schritte, statt sie parallel gegeneinander laufen
# zu lassen (sonst baut jeder die Quellen des anderen neu).  Der Lock ist
# reentrant (scripts/lib/build-lock.sh), verschachtelte Aufrufe deadlocken nicht.
. scripts/lib/build-lock.sh
rkos_build_lock
export PATH="$HOME/.cargo/bin:$PATH"

CLEAN=0
for arg in "$@"; do
  case "$arg" in
    --clean) CLEAN=1 ;;
    -h|--help) sed -n '2,22p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "make-release-image: unknown argument: $arg" >&2; exit 2 ;;
  esac
done

DIST=dist
STAGE=build/release-stage
KERNEL=crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel
BOOTLOADER=crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi
APPS=build/apps/system.rkos
IMG="$DIST/rkos-esp.img"
SHA="$IMG.sha256"
MANIFEST="$DIST/MANIFEST.txt"

if [ "$CLEAN" = 1 ]; then
  rm -f "$IMG" "$SHA" "$MANIFEST"
  rm -rf "$STAGE"
  echo "== cleaned release outputs =="
fi
mkdir -p "$DIST" "$STAGE/EFI/BOOT"

echo "== building kernel (release, default features = Desktop) =="
(cd crates/kernel/kernel-boot && cargo build --release)

echo "== building UEFI bootloader =="
(cd crates/bootloader && cargo build --release)

echo "== building desktop process (de.elf) =="
scripts/build-de-elf.sh

echo "== building RKPK system package =="
scripts/build-apps.sh

for path in "$KERNEL" "$BOOTLOADER" "$APPS"; do
  [ -s "$path" ] || { echo "FAIL: missing build output $path" >&2; exit 1; }
done

# The kernel banner is the user-visible rkos version (the Cargo package
# versions are still 0.1.0); keep the manifest consistent with `version`.
VERSION="$(sed -n 's/.*context.version = "\([^" ]*\).*/\1/p' crates/kernel/kernel/src/lib.rs | head -1)"
[ -n "$VERSION" ] || VERSION="0.2.0"
COMMIT="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
COMMIT_FULL="$(git rev-parse HEAD 2>/dev/null || echo unknown)"
# Fixed timestamp makes repeated runs byte-identical as long as inputs are.
EPOCH="$(git log -1 --format=%ct 2>/dev/null || date +%s)"
export SOURCE_DATE_EPOCH="$EPOCH"

rm -rf "$STAGE"
mkdir -p "$STAGE/EFI/BOOT"
cp "$BOOTLOADER" "$STAGE/EFI/BOOT/BOOTAA64.EFI"
cp "$KERNEL" "$STAGE/EFI/BOOT/rkos-kernel.elf"
cp "$APPS" "$STAGE/EFI/BOOT/system.rkos"
cat > "$STAGE/EFI/BOOT/README.TXT" <<TXT
rkos $VERSION - $COMMIT

Boot:  UEFI -> \\EFI\\BOOT\\BOOTAA64.EFI
Menu:  [k] Kernel starten (Standard, 5 s), [t] UEFI-Terminal
Input: Seriell 115200 8N1 (PL011) + virtio-keyboard
       Im UEFI-Menue und in der Kernel-Shell funktioniert die
       Seriell-Konsole; im QEMU-Fenster zusaetzlich Tastatur/Maus.
Graphik: ramfb (QEMU: -device ramfb) oder GOP/Framebuffer.
Hinweis: Ohne Grafik ist die serielle Konsole die primaere Ausgabe.

System-Paket: RKPK beim Bootloader unter \EFI\BOOT\system.rkos
              (Format: docs/PACKAGE.md)
Image: 64 MiB FAT32, Label RKOS
More:  docs/BOOT-IMAGES.md, docs/PACKAGE.md
TXT

# Normalise all timestamps inside the staged tree; mcopy -m preserves them.
find "$STAGE" -exec touch -d "@$EPOCH" {} +

echo "== creating $IMG (64 MiB FAT32, label RKOS) =="
rm -f "$IMG"
dd if=/dev/zero of="$IMG" bs=1M count=64 status=none
# --invariant plus a fixed volume id keep the image reproducible.
mkfs.vfat -F32 -n RKOS -i 524b4f53 --invariant "$IMG" >/dev/null
export MTOOLS_SKIP_CHECK=1
mcopy -s -m -i "$IMG" "$STAGE/EFI" ::/

HASH="$(sha256sum "$IMG" | awk '{print $1}')"
SIZE="$(stat -c%s "$IMG")"
printf '%s  %s\n' "$HASH" "$(basename "$IMG")" > "$SHA"

{
  echo "rkos release image"
  echo "version=$VERSION"
  echo "commit=$COMMIT"
  echo "commit_full=$COMMIT_FULL"
  echo "built_utc=$(date -u -d "@$EPOCH" '+%Y-%m-%dT%H:%M:%SZ')"
  echo "image=$IMG"
  echo "image_size_bytes=$SIZE"
  echo "image_sha256=$HASH"
  echo "image_label=RKOS"
  echo "image_fstype=FAT32"
  echo "image_size_mib=64"
  echo "system_package=system.rkos (RKPK)"
  echo "contents:"
  for f in "$STAGE/EFI/BOOT/BOOTAA64.EFI" "$STAGE/EFI/BOOT/rkos-kernel.elf" "$STAGE/EFI/BOOT/system.rkos" "$STAGE/EFI/BOOT/README.TXT"; do
    rel="${f#"$STAGE"/}"
    printf '  %s size=%s sha256=%s\n' "$rel" "$(stat -c%s "$f")" "$(sha256sum "$f" | awk '{print $1}')"
  done
} > "$MANIFEST"

echo
echo "release image: $IMG"
echo "sha256:        $HASH"
echo "size:          $SIZE bytes"
echo "manifest:      $MANIFEST"
