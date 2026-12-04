#!/usr/bin/env bash
# Install the rkos pre-push hook.
#
# The hook runs `scripts/verify-all.sh --quick` (layering + host unit tests)
# and blocks the push when it fails.  The hook lives only in .git/hooks; it is
# never committed, so checkouts without this script simply have no hook.
#
# usage: scripts/install-hooks.sh [--uninstall]
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

if [ ! -d .git ]; then
  echo "install-hooks: .git fehlt (kein Git-Checkout)" >&2
  exit 1
fi
HOOK=.git/hooks/pre-push

if [ "${1:-}" = "--uninstall" ]; then
  if [ -f "$HOOK" ] && grep -q 'rkos verify-all pre-push' "$HOOK"; then
    rm -f "$HOOK"
    echo "install-hooks: pre-push entfernt"
  else
    echo "install-hooks: kein von verify-all installierter pre-push Hook"
  fi
  exit 0
fi

mkdir -p .git/hooks
if [ -f "$HOOK" ] && ! grep -q 'rkos verify-all pre-push' "$HOOK"; then
  backup="$HOOK.bak.$(date +%Y%m%d-%H%M%S)"
  cp "$HOOK" "$backup"
  echo "install-hooks: bestehender pre-push gesichert nach $backup"
fi

cat >"$HOOK" <<'EOF'
#!/bin/sh
# rkos verify-all pre-push (installed by scripts/install-hooks.sh)
# Skip with RKOS_SKIP_VERIFY_HOOK=1 (or git push --no-verify).
[ "${RKOS_SKIP_VERIFY_HOOK:-0}" = "1" ] && exit 0
ROOT=$(git rev-parse --show-toplevel 2>/dev/null) || exit 0
exec "$ROOT/scripts/verify-all.sh" --quick
EOF
chmod +x "$HOOK"
echo "install-hooks: pre-push -> scripts/verify-all.sh --quick"
echo "install-hooks: umgehen mit RKOS_SKIP_VERIFY_HOOK=1 oder git push --no-verify"
