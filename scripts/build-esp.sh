#!/usr/bin/env bash
# Pack a UEFI application (and optionally the rkos kernel + system package) into
# a FAT32 ESP.
# usage: scripts/build-esp.sh <bootaa64.efi> [out.img] [size_mb] [kernel.elf|none] [system.rkos|auto|none]
#
# The kernel is copied to \EFI\BOOT\rkos-kernel.elf so the bootloader can load
# it. If the 4th argument is omitted, the standard kernel build output is used
# when present; pass "none" to build a terminal-only fallback image.
#
# The 5th argument controls the RKPK system package (default: auto):
#   auto        build the app ELFs and pack build/apps/system.rkos
#   none        no system.rkos -> bootloader falls back to the UEFI terminal
#   <file>      copy an already built RKPK blob
set -euo pipefail
cd "$(dirname "$0")/.."
# Serialize with the other heavy builds (scripts/lib/build-lock.sh, reentrant).
. scripts/lib/build-lock.sh
rkos_build_lock

EFI="${1:?usage: build-esp.sh <app.efi> [out.img] [size_mb] [kernel.elf|none] [system.rkos|auto|none]}"
OUT="${2:-build/esp.img}"
SIZE="${3:-64}"
KERNEL="${4:-auto}"
APPS="${5:-auto}"
if [ "$KERNEL" = "auto" ]; then
  KERNEL="crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel"
fi
if [ "$APPS" = "auto" ]; then
  scripts/build-apps.sh
  APPS=build/apps/system.rkos
fi
mkdir -p "$(dirname "$OUT")"
rm -f "$OUT"
dd if=/dev/zero of="$OUT" bs=1M count="$SIZE" status=none
mkfs.vfat -F32 -n ESP "$OUT" >/dev/null
export MTOOLS_SKIP_CHECK=1
mmd -i "$OUT" ::/EFI ::/EFI/BOOT
mcopy -i "$OUT" "$EFI" ::/EFI/BOOT/BOOTAA64.EFI
if [ "$KERNEL" != "none" ] && [ -f "$KERNEL" ]; then
  mcopy -i "$OUT" "$KERNEL" ::/EFI/BOOT/rkos-kernel.elf
  echo "ESP: $OUT ($(du -h "$EFI" | cut -f1) app + $(du -h "$KERNEL" | cut -f1) kernel)"
else
  echo "ESP: $OUT ($(du -h "$EFI" | cut -f1) app, no kernel -> UEFI terminal fallback)"
fi
if [ "$APPS" != "none" ] && [ -f "$APPS" ]; then
  mcopy -i "$OUT" "$APPS" ::/EFI/BOOT/system.rkos
  echo "ESP: system.rkos $(du -h "$APPS" | cut -f1) -> \\EFI\\BOOT\\system.rkos"
else
  echo "ESP: no system.rkos -> bootloader falls back to UEFI terminal"
fi
