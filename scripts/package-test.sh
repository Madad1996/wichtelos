#!/usr/bin/env bash
# Regression test for the RKPK system package (system.rkos).
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

echo "== rkos-pkg host tests =="
cargo test --quiet --manifest-path crates/pkg/Cargo.toml

TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT HUP INT TERM
mkdir -p "$TMP/root/system" "$TMP/root/apps" "$TMP/root/etc" "$TMP/root/modules"
printf '\177ELFstart' > "$TMP/root/system/start"
chmod 0755 "$TMP/root/system/start"
printf 'app' > "$TMP/root/apps/demo.elf"
printf 'motd' > "$TMP/root/etc/motd"
printf 'ko' > "$TMP/root/modules/fat32.ko"

cargo run --quiet --manifest-path crates/pkg/Cargo.toml --bin rkos-pkg-build -- \
  --out "$TMP/system.rkos" "$TMP/root"

[ "$(dd if="$TMP/system.rkos" bs=1 count=4 status=none)" = "RKP1" ] || {
  echo "FAIL: magic is not RKP1" >&2
  exit 1
}
cargo run --quiet --manifest-path crates/pkg/Cargo.toml --bin rkos-pkg-build -- \
  --check "$TMP/system.rkos"

# Corrupt the CRC-covered payload and expect the checker to reject it.
cp "$TMP/system.rkos" "$TMP/broken.rkos"
printf '\377' | dd of="$TMP/broken.rkos" bs=1 seek="$(($(wc -c <"$TMP/broken.rkos") - 1))" conv=notrunc status=none
if cargo run --quiet --manifest-path crates/pkg/Cargo.toml --bin rkos-pkg-build -- \
  --check "$TMP/broken.rkos" >/dev/null 2>&1; then
  echo "FAIL: corrupted package was accepted" >&2
  exit 1
fi

echo "PACKAGE: OK ($(du -h "$TMP/system.rkos" | cut -f1))"
