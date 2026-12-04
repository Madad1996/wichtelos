#!/usr/bin/env bash
# Build the rkos x86_64 M1 image: UEFI loader + bare-metal kernel in a
# 64 MiB FAT32 EFI System Partition.
#
# usage: scripts/build-x86.sh [--no-build] [--out FILE] [--size MiB]
#
# Output: dist/rkos-x86_64.img (label RKOSX64)
#   \EFI\BOOT\BOOTX64.EFI          UEFI loader (PE32+ x86_64)
#   \EFI\BOOT\rkos-kernel-x86.elf  kernel ELF (x86_64, loaded at 0x100000)
set -euo pipefail
cd "$(dirname "$0")/.."
# Serialize with the other heavy builds (scripts/lib/build-lock.sh, reentrant).
. scripts/lib/build-lock.sh
rkos_build_lock

export PATH="$HOME/.cargo/bin:$PATH"

OUT=dist/rkos-x86_64.img
SIZE_MB=64
BUILD=1
while [ $# -gt 0 ]; do
    case "$1" in
        --no-build) BUILD=0; shift ;;
        --out) OUT="$2"; shift 2 ;;
        --size) SIZE_MB="$2"; shift 2 ;;
        -h|--help) sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "build-x86: unknown argument: $1" >&2; exit 2 ;;
    esac
done

LOADER=crates/bootloader-x86/target/x86_64-unknown-uefi/release/rkos-bootloader-x86.efi
KERNEL=crates/kernel/kernel-x86/target/x86_64-unknown-none/release/rkos-kernel-x86

if [ "$BUILD" = 1 ]; then
    echo "[1/3] kernel (x86_64-unknown-none)"
    (cd crates/kernel/kernel-x86 && cargo build --release)
    echo "[2/3] UEFI loader (x86_64-unknown-uefi)"
    (cd crates/bootloader-x86 && cargo build --release)
else
    echo "[1/3] build skipped"
    echo "[2/3] build skipped"
fi

[ -f "$LOADER" ] || { echo "build-x86: missing $LOADER" >&2; exit 1; }
[ -f "$KERNEL" ] || { echo "build-x86: missing $KERNEL" >&2; exit 1; }

# Sanity checks: the image is useless if the loader is not PE32+ x86_64 or the
# kernel is not an x86_64 ELF at 0x100000.
LOADER_DESC=$(file -b "$LOADER")
case "$LOADER_DESC" in
    *PE32+*x86-64*) ;;
    *) echo "build-x86: loader is not a PE32+ x86_64 image: $LOADER_DESC" >&2; exit 1 ;;
esac
KERNEL_DESC=$(file -b "$KERNEL")
case "$KERNEL_DESC" in
    *ELF*64-bit*x86-64*) ;;
    *) echo "build-x86: kernel is not an x86_64 ELF: $KERNEL_DESC" >&2; exit 1 ;;
esac
KENTRY=$(readelf -h "$KERNEL" | awk '/Entry point address/ { print $4 }')
[ "$KENTRY" = "0x100000" ] || { echo "build-x86: unexpected kernel entry $KENTRY (want 0x100000)" >&2; exit 1; }

echo "[3/3] assembling $OUT (${SIZE_MB} MiB FAT32, label RKOSX64)"
mkdir -p "$(dirname "$OUT")"
rm -f "$OUT"
dd if=/dev/zero of="$OUT" bs=1M count="$SIZE_MB" status=none
# Fixed volume id 0x524B4F53 ("RKOS") for reproducible images.
mkfs.vfat -F32 -n RKOSX64 -i 524B4F53 "$OUT" >/dev/null
export MTOOLS_SKIP_CHECK=1
mmd -i "$OUT" ::/EFI ::/EFI/BOOT
mcopy -i "$OUT" "$LOADER" ::/EFI/BOOT/BOOTX64.EFI
mcopy -i "$OUT" "$KERNEL" ::/EFI/BOOT/rkos-kernel-x86.elf

echo
echo "image:  $OUT ($(du -h "$OUT" | cut -f1), $SIZE_MB MiB)"
echo "loader: $LOADER ($(du -h "$LOADER" | cut -f1))"
echo "kernel: $KERNEL ($(du -h "$KERNEL" | cut -f1), entry $KENTRY)"
echo "sha256: $(sha256sum "$OUT" | cut -d' ' -f1)"
mdir -i "$OUT" ::/EFI/BOOT
