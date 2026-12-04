#!/usr/bin/env bash
# Quick drift check: every `crates/...` and `scripts/...` path mentioned in
# docs/*.md must exist in this checkout.
#
# No network, no builds, no writes. Exit 0 when every referenced path exists,
# 1 when at least one is missing (prints file:line and the missing path).
#
# Paths are taken literally; a trailing `.`/`,`/`;`/`:` is stripped, and shell
# globs (`crates/apps/*`) are expanded. Placeholder forms with `<...>` or
# `{...}` are skipped because they are not concrete paths.
set -euo pipefail
cd "$(dirname "$0")/.."

missing=0
checked=0
while IFS=: read -r file line ref; do
  path=${ref%[.,;:]}
  case "$path" in
    *'<'*|*'>'*|*'{'*|*'}'*) continue ;;
  esac
  checked=$((checked + 1))
  if [ -e "$path" ]; then
    continue
  fi
  if [[ "$path" == *'*'* ]] && compgen -G "$path" >/dev/null; then
    continue
  fi
  printf 'MISSING %s (%s:%s)\n' "$path" "$file" "$line"
  missing=$((missing + 1))
done < <(grep -rHnoE '(crates|scripts)/[A-Za-z0-9_./*-]+' docs/*.md || true)

if [ "$missing" -ne 0 ]; then
  printf 'check-docs: %d missing path(s), %d checked\n' "$missing" "$checked" >&2
  exit 1
fi
printf 'check-docs: OK (%d paths)\n' "$checked"
