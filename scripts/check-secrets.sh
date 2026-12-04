#!/usr/bin/env bash
# Scan git-tracked files for secrets (private keys, tokens, .env-like names).
#
#   scripts/check-secrets.sh     # exit 0 = clean, 1 = findings, 2 = error
#
# Only the index counts: untracked/ignored files (e.g. .ssh/) are not scanned.
# Wired into git via githooks/pre-push; enable once per clone:
#   git config core.hooksPath githooks
set -uo pipefail
cd "$(dirname "$0")/.."

SELF="scripts/check-secrets.sh"
# The scanner necessarily contains the patterns themselves; skip it.
PATTERNS='BEGIN .*PRIVATE KEY|-----BEGIN|ghp_[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16}|sk-[A-Za-z0-9_-]{20,}|xox[baprs]-[A-Za-z0-9-]{10,}'

fail=0
hits="$(git grep -n -o -I -E "$PATTERNS" -- . ":(exclude)$SELF")"
grep_rc=$?
if [ "$grep_rc" -gt 1 ]; then
  echo "check-secrets: git grep fehlgeschlagen (rc=$grep_rc)" >&2
  exit 2
fi
if [ -n "$hits" ]; then
  printf '%s\n' "$hits"
  fail=1
fi

# .env-artige Dateinamen (Beispiele/Vorlagen ausgenommen)
envhits="$(git ls-files | grep -E '(^|/)\.env($|\.)|\.env$' | grep -Ev '\.(example|sample|template|dist)$' || true)"
if [ -n "$envhits" ]; then
  printf '%s\n' "$envhits" | while IFS= read -r f; do
    printf '%s:1: .env-Datei (Zugangsdaten)\n' "$f"
  done
  fail=1
fi

if [ "$fail" -ne 0 ]; then
  echo "check-secrets: SECRETS GEFUNDEN - Commit/Push blockiert. Dateien entfernen, Schluessel rotieren." >&2
  exit 1
fi
echo "check-secrets: OK - keine Secrets in $(git ls-files | wc -l) getrackten Dateien"
