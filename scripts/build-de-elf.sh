#!/usr/bin/env bash
# Build the desktop process image `de.elf` (phase C).
#
# The image is a freestanding AArch64 ELF (ET_EXEC at 0x6000_0000, see
# crates/de-bin/de.ld). `/system/start` (docs/PACKAGE.md) launches it later;
# this script only produces the artifact under build/de.elf.
#
# usage: scripts/build-de-elf.sh
set -euo pipefail
cd "$(dirname "$0")/.."

# Alle Agenten teilen sich Workspace und Cargo-Targets: ein globaler Build-Lock
# serialisiert die schweren Schritte, statt sie parallel gegeneinander laufen
# zu lassen (sonst baut jeder die Quellen des anderen neu).  Der Lock ist
# reentrant (scripts/lib/build-lock.sh), verschachtelte Aufrufe deadlocken nicht.
. scripts/lib/build-lock.sh
rkos_build_lock
export PATH="$HOME/.cargo/bin:$PATH"

(cd crates/de-bin && cargo build --release --target aarch64-unknown-none --features sys)
mkdir -p build
cp crates/de-bin/target/aarch64-unknown-none/release/de build/de.elf
echo "de.elf: build/de.elf ($(du -h build/de.elf | cut -f1))"
