#!/usr/bin/env bash
# Put the Game Boy ROMs, the Doom WAD and BusyBox onto a FAT32 data disk.
#
# ROMs and BusyBox are no longer part of the RKPK system package: every rkos
# VM gets a writable FAT32 data disk as second virtio-blk (mounted as /disk).
# The apps search /disk/roms first, then /roms; the Shell searches `/apps`
# and `/disk/bin` for commands.  This script fills an existing image:
#
#   * roms/*.gb                          -> ::/roms  (all Game Boy ROMs)
#   * crates/gb/testdata/tobu.gb         -> ::/roms  (unless already shipped)
#   * build/apps/root/roms/freedoom1.wad -> ::/roms  (E1M1 subset, built on
#                                          demand by scripts/make-doom-wad.py)
#   * tools/busybox/aarch64/busybox      -> ::/bin/busybox
#
# Idempotent: directories are created only when missing and files are copied
# with `mcopy -o`, so re-running only refreshes the contents.
#
# usage: scripts/populate-data-disk.sh <disk.img>
#
# Examples:
#   scripts/populate-data-disk.sh build/agents/roms-to-disk/data.img
#   MTOOLS_SKIP_CHECK=1 scripts/populate-data-disk.sh build/disk.img
set -euo pipefail
cd "$(dirname "$0")/.."

IMG="${1:?usage: populate-data-disk.sh <disk.img>}"
[ -f "$IMG" ] || { echo "populate-data-disk: image not found: $IMG" >&2; exit 1; }
for tool in mdir mmd mcopy; do
  command -v "$tool" >/dev/null 2>&1 || {
    echo "populate-data-disk: missing tool: $tool (install mtools)" >&2
    exit 1
  }
done
# mtools rejects images with an unusual BPB/label combination; the kernel and
# mkfs.vfat write exactly that kind of (valid) image.
export MTOOLS_SKIP_CHECK=1

IMG_BYTES="$(stat -c%s "$IMG")"
if ! mdir -i "$IMG" ::/ >/dev/null 2>&1; then
  echo "populate-data-disk: $IMG is not a readable FAT filesystem" >&2
  exit 1
fi

# --- collect sources ---------------------------------------------------------
SOURCES=()
add_source() {
  local file="$1" base existing
  [ -f "$file" ] || return 0
  base="$(basename "$file")"
  if [ "${#SOURCES[@]}" -gt 0 ]; then
    for existing in "${SOURCES[@]}"; do
      [ "$(basename "$existing")" = "$base" ] && return 0
    done
  fi
  SOURCES+=("$file")
}

for rom in roms/*.gb roms/*.gbc; do
  add_source "$rom"
done
# Tobu is the test ROM; ship it next to the user ROMs unless a same-named ROM
# is already selected above.
add_source crates/gb/testdata/tobu.gb

# Full Freedoom is ~28 MiB and does not fit next to the ROMs on the 32 MiB
# data disk; the Doom app only needs the E1M1 subset (map + used textures).
WAD="build/apps/root/roms/freedoom1.wad"
if [ ! -f "$WAD" ] || { [ -f roms/freedoom1.wad ] && [ roms/freedoom1.wad -nt "$WAD" ]; }; then
  if [ ! -f roms/freedoom1.wad ]; then
    echo "populate-data-disk: roms/freedoom1.wad missing, no Doom WAD" >&2
  else
    mkdir -p "$(dirname "$WAD")"
    echo "== building Doom WAD subset: $WAD =="
    python3 scripts/make-doom-wad.py roms/freedoom1.wad "$WAD"
  fi
fi
add_source "$WAD"

# BusyBox is not in the system package either: it lives on the data disk and
# is found through the Shell PATH (/apps:/disk/bin).
BUSYBOX_SRC="tools/busybox/aarch64/busybox"
[ -f "$BUSYBOX_SRC" ] || BUSYBOX_SRC="build/apps/root/apps/busybox"
if [ ! -f "$BUSYBOX_SRC" ]; then
  echo "populate-data-disk: busybox missing (looked at tools/busybox/aarch64/busybox)" >&2
  echo "  build it once with scripts/fetch-busybox.sh" >&2
  exit 1
fi
BUSYBOX_BYTES="$(stat -c%s "$BUSYBOX_SRC")"

if [ "${#SOURCES[@]}" -eq 0 ]; then
  echo "populate-data-disk: no ROMs/WAD found (nothing to copy)" >&2
  exit 1
fi

# --- size check --------------------------------------------------------------
TOTAL=0
for file in "${SOURCES[@]}"; do
  TOTAL=$((TOTAL + $(stat -c%s "$file")))
done
TOTAL=$((TOTAL + BUSYBOX_BYTES))
if [ "$TOTAL" -ge "$IMG_BYTES" ]; then
  echo "populate-data-disk: $TOTAL bytes do not fit into $IMG_BYTES bytes ($IMG)" >&2
  echo "  need a bigger data disk (32 MiB is the configured default)" >&2
  exit 1
fi

# --- copy --------------------------------------------------------------------
if ! mdir -i "$IMG" ::/roms >/dev/null 2>&1; then
  echo "mmd ::/roms"
  mmd -i "$IMG" ::/roms
fi
if ! mdir -i "$IMG" ::/bin >/dev/null 2>&1; then
  echo "mmd ::/bin"
  mmd -i "$IMG" ::/bin
fi

echo "== populating $IMG ($((IMG_BYTES / 1024 / 1024)) MiB FAT32) =="
for file in "${SOURCES[@]}"; do
  base="$(basename "$file")"
  echo "  mcopy $file -> ::/roms/$base"
  mcopy -o -i "$IMG" "$file" "::/roms/$base"
done
echo "  mcopy $BUSYBOX_SRC -> ::/bin/busybox"
mcopy -o -i "$IMG" "$BUSYBOX_SRC" "::/bin/busybox"

# --- report ------------------------------------------------------------------
echo "== /roms on $IMG =="
mdir -i "$IMG" ::/roms
echo "== /bin on $IMG =="
mdir -i "$IMG" ::/bin
echo "copied: ${#SOURCES[@]} ROM/WAD files + busybox, $TOTAL bytes"
