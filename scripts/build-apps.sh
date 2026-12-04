#!/usr/bin/env bash
# Build the desktop app ELF binaries and pack them into an RKPK system package
# (build/apps/system.rkos).
#
# Outputs (under build/apps/):
#   terminal.elf (process) sysinfo.elf files.elf gb.elf settings.elf nano.elf
#   root/                    staging tree for the package
#   system.rkos              RKPK package (magic RKP1)
#
# usage: scripts/build-apps.sh [--skip-build]
set -euo pipefail
cd "$(dirname "$0")/.."

# Alle Agenten teilen sich Workspace und Cargo-Targets: ein globaler Build-Lock
# serialisiert die schweren Schritte, statt sie parallel gegeneinander laufen
# zu lassen (sonst baut jeder die Quellen des anderen neu).  Der Lock ist
# reentrant (scripts/lib/build-lock.sh), verschachtelte Aufrufe deadlocken nicht.
. scripts/lib/build-lock.sh
rkos_build_lock
export PATH="$HOME/.cargo/bin:$PATH"

SKIP_BUILD=0
if [ "${1:-}" = "--skip-build" ]; then
  SKIP_BUILD=1
fi

OUT=build/apps
ABS_OUT="$(pwd)/$OUT"
ROOT="$OUT/root"
rm -rf "$ROOT"
mkdir -p "$ROOT/system" "$ROOT/apps" "$ROOT/etc" "$ROOT/modules"

APPS="terminal sysinfo files gb settings nano"
if [ "$SKIP_BUILD" = 0 ]; then
  for app in $APPS; do
    echo "== building $app.elf =="
    (cd "crates/apps/$app" && cargo build --release --target aarch64-unknown-none --features app --bin "$app")
    cp "crates/apps/$app/target/aarch64-unknown-none/release/$app" "$OUT/$app.elf"
  done
else
  for app in $APPS; do
    [ -f "$OUT/$app.elf" ] || { echo "FAIL: $OUT/$app.elf missing (no --skip-build)" >&2; exit 1; }
  done
fi

# Framework apps (scripts/new-app.sh) build as their own process binaries.
if [ -f scripts/framework-apps.list ]; then
  while read -r app; do
    [ -n "$app" ] || continue
    echo "== building framework app $app =="
    base="${app%-framework}"
    (cd "crates/apps/$app" && cargo build --release --target aarch64-unknown-none --bin "$base")
    cp "crates/apps/$app/target/aarch64-unknown-none/release/$base" "$OUT/$base.elf"
    cp "$OUT/$base.elf" "$ROOT/apps/$base.elf"
    chmod 0755 "$ROOT/apps/$base.elf"
  done < scripts/framework-apps.list
fi

# Terminal is a real EL0 process (surface-client window + VFS shell), not an
# App-ABI image. Build it over the old App-ABI terminal.elf.
echo "== building terminal.elf (process) =="
(cd crates/apps/terminal-shell && cargo build --release --target aarch64-unknown-none --features sys --bin terminal)
cp crates/apps/terminal-shell/target/aarch64-unknown-none/release/terminal "$OUT/terminal.elf"
cp "$OUT/terminal.elf" "$ROOT/apps/terminal.elf"

# Settings as a framework process (overwrites the legacy App-ABI settings.elf).
echo "== building settings.elf (process) =="
(cd crates/apps/settings-framework && cargo build --release --target aarch64-unknown-none --bin settings)
cp crates/apps/settings-framework/target/aarch64-unknown-none/release/settings "$OUT/settings.elf"
cp "$OUT/settings.elf" "$ROOT/apps/settings.elf"

# Sysinfo as a framework process.
echo "== building sysinfo.elf (process) =="
(cd crates/apps/sysinfo-framework && cargo build --release --target aarch64-unknown-none --bin sysinfo)
cp crates/apps/sysinfo-framework/target/aarch64-unknown-none/release/sysinfo "$OUT/sysinfo.elf"
cp "$OUT/sysinfo.elf" "$ROOT/apps/sysinfo.elf"

# Rust `std` port demo: plain `std` binary linked against the rkos PAL
# (aarch64-rkos + `-Z build-std`). Skipped gracefully when nightly is missing.
if rustc +nightly --print sysroot >/dev/null 2>&1; then
  echo "== building std-hello.elf (std) =="
  scripts/build-std.sh >/dev/null || { echo "FAIL: std build" >&2; exit 1; }
  scripts/build-std-app.sh crates/apps/std-hello/Cargo.toml --features std >/dev/null \
    || { echo "FAIL: std-hello build" >&2; exit 1; }
  cp std-port/target/aarch64-rkos/release/std-hello "$OUT/std-hello.elf"
  echo "std-hello.elf: $OUT/std-hello.elf (Testartefakt, nicht im Paket)"
else
  echo "note: nightly toolchain missing, skipping std-hello.elf" >&2
fi

# First process: keep the small syscall smoke binary until the userland
# launcher lands.
# First process: the userland desktop when it is built, otherwise the ABI test.
if [ -f build/de.elf ]; then
  cp build/de.elf "$ROOT/system/start"
  echo "start: build/de.elf (desktop process)"
else
  cp tools/busybox/aarch64/syscall-hello "$ROOT/system/start"
  echo "start: syscall-hello (no build/de.elf; run scripts/build-de-elf.sh)"
fi
chmod 0755 "$ROOT/system/start"
# Test binaries and BusyBox are NOT part of the RKPK package anymore:
#   * BusyBox lives on the writable data disk as `/disk/bin/busybox` (put
#     there by scripts/populate-data-disk.sh); the Shell searches `/apps` and
#     `/disk/bin` for bare `run <name>`/PATH commands.
#   * hello/std-hello/syscall-hello stay build/test artifacts (build/apps/,
#     scripts/*test*) and never go into the package or dist/.
echo "apps: keine Testbinaries/BusyBox im Paket (BusyBox auf /disk/bin via scripts/populate-data-disk.sh)"

# Example wallpapers: packaged into /etc/wallpapers (system package, replaced
# on update). Users put their own images into /disk/wallpapers at runtime.
if [ -d assets/wallpapers ]; then
  mkdir -p "$ROOT/etc/wallpapers"
  cp -f assets/wallpapers/*.png assets/wallpapers/*.jpg "$ROOT/etc/wallpapers/" 2>/dev/null || true
  echo "wallpapers: $(ls "$ROOT/etc/wallpapers" | wc -l) Dateien in /etc/wallpapers"
else
  echo "note: assets/wallpapers missing (no example wallpapers)" >&2
fi

mkdir -p "$ROOT/etc/rkos"
if [ ! -f "$ROOT/etc/rkos/settings.default.conf" ]; then
  cat > "$ROOT/etc/rkos/settings.default.conf" <<'CONF'
# rkos Standard-Einstellungen (Stand: Dashboard-Image build/disk.img)
theme=orchis-dark
accent=#7c6cf5
utc_offset_minutes=60
timezone_label=CET
clock_24h=true
show_seconds=false
show_date=true
display_width=1024
display_height=768
volume=70
wallpaper=/etc/wallpapers/sonnenuntergang.png
CONF
fi

cat > "$ROOT/etc/motd" <<'TXT'
rkos 0.2.0 - System-Paket /system, /apps, /modules - ROMs/data auf /disk
TXT

# ROMs and Doom WADs are NOT part of the RKPK system package anymore.  They
# live on the writable FAT32 data disk (`/disk/roms`, second virtio-blk) and
# are put there by scripts/populate-data-disk.sh.  Packing them here only
# bloated every system update and made the boot package hit the 16 MiB limit.
echo "roms: keine ROMs im Paket (Datenplatte /disk/roms, siehe scripts/populate-data-disk.sh)"
if [ -f build/modules/fat32.ko ]; then
  cp build/modules/fat32.ko "$ROOT/modules/fat32.ko"
else
  echo "note: build/modules/fat32.ko missing (build crates/modules/fat32 first)" >&2
fi

echo "== packing system.rkos =="
cargo run --quiet --manifest-path crates/pkg/Cargo.toml --bin rkos-pkg-build -- \
  --out "$ABS_OUT/system.rkos" "$ROOT"
cp "$OUT/system.rkos" build/system.rkos
echo "package: $ABS_OUT/system.rkos ($(du -h "$OUT/system.rkos" | cut -f1))"
