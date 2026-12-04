#!/usr/bin/env bash
# Create a new framework app under crates/apps/<name>.
# usage: scripts/new-app.sh <name> [label]
set -euo pipefail
cd "$(dirname "$0")/.."
NAME="${1:?usage: new-app.sh <name> [label]}"
LABEL="${2:-$NAME}"
case "$NAME" in
  *[!a-z0-9-]*|'') echo "new-app: name must be lower-case letters, digits, '-'" >&2; exit 2 ;;
esac
DEST="crates/apps/$NAME"
[ -e "$DEST" ] && { echo "new-app: $DEST already exists" >&2; exit 2; }
mkdir -p "$DEST/src" "$DEST/.cargo"
cp crates/app-framework/template/Cargo.toml "$DEST/Cargo.toml"
cp crates/app-framework/template/app.ld "$DEST/app.ld"
cp crates/app-framework/template/.cargo/config.toml "$DEST/.cargo/config.toml"
cp crates/app-framework/template/main.rs "$DEST/src/main.rs"
sed -i "s/__NAME__/$NAME/g; s/__LABEL__/$LABEL/g" "$DEST/Cargo.toml" "$DEST/src/main.rs"
touch scripts/framework-apps.list
grep -qx "$NAME" scripts/framework-apps.list || echo "$NAME" >> scripts/framework-apps.list
echo "created $DEST (added to scripts/framework-apps.list)"
echo "build: scripts/build-apps.sh"
