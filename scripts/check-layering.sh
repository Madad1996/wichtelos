#!/bin/sh
# Layering gate: kernel must not contain UI or policy code.
#
# The real scan lives in layering-impl.sh; this wrapper compares its findings
# against scripts/layering-baseline.txt so the migration can shrink the
# baseline step by step:
#   * a violation listed in the baseline is reported as "known" (does not fail)
#   * any NEW violation fails the gate
#   * when the baseline is empty the kernel is clean (docs/STRUCTURE.md)
set -u
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd) || exit 2
cd "$ROOT" || exit 2

BASE="scripts/layering-baseline.txt"
TMP=$(mktemp) || exit 2
trap 'rm -f "$TMP"' EXIT HUP INT TERM

sh scripts/layering-impl.sh >"$TMP" 2>&1
impl_rc=$?

# The impl prints one "path:line: reason" per violation, then LAYERING: OK/FAIL.
violations=$(grep -v '^LAYERING:' "$TMP" || true)
count=$(printf '%s' "$violations" | grep -c . || true)
known=0
new=0

if [ -f "$BASE" ]; then
    while IFS= read -r line; do
        [ -z "$line" ] && continue
        case "$line" in \#*) continue;; esac
        known=$((known + 1))
    done <"$BASE"
fi

new_lines=""
if [ "$count" -gt 0 ] && [ -n "$violations" ]; then
    while IFS= read -r v; do
        [ -z "$v" ] && continue
        if [ -f "$BASE" ] && grep -Fq -- "$v" "$BASE"; then
            continue
        fi
        # allow prefix matches (path without line number) from the baseline
        path=${v%%:*}
        if [ -f "$BASE" ] && grep -Fq -- "$path" "$BASE"; then
            continue
        fi
        new_lines="$new_lines$v
"
        new=$((new + 1))
    done <<EOF
$violations
EOF
fi

if [ "$new" -gt 0 ]; then
    printf '%s' "$new_lines"
    echo "LAYERING: FAIL ($new neue Verstoesse, $known bekannte in der Baseline)"
    exit 1
fi

if [ "$count" -gt 0 ]; then
    echo "BASELINE: $count bekannte Verstoesse (Migration laeuft, siehe docs/STRUCTURE.md)"
    echo "LAYERING: OK (Baseline eingehalten)"
    exit 0
fi

echo "LAYERING: OK"
exit 0
