#!/bin/sh
# Mechanically enforce the kernel layering rules.
#
# Rules (docs/ARCHITECTURE.md, "Schichtregeln (verbindlich)"):
#   * The kernel must not depend on any UI crate: rkos-de, rkos-theme,
#     rkos-compositor, rkos-bootsplash, rkos-gfx or rkos-app-abi (neither in
#     Cargo.toml nor in source references).
#   * No UI policy: no Palette/Rgb/Theme, no colour literals, no launcher or
#     window logic in kernel/src.
#   * Exceptions require a `// LAYERING-ALLOW: <reason>` marker AND an entry in
#     docs/STRUCTURE.md section 6. The default whitelist is empty.
#
# POSIX sh, no network, no build. Exit 0 on success, 1 on violations.
# usage: scripts/check-layering.sh
set -u

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd) || exit 2
cd "$ROOT" || exit 2

bad=0

# Strip // and /* */ comments so documentation and TODO notes do not count as
# code references. Strings containing // are rare in these files; the
# heuristic is deliberately conservative enough for this tree.
scan_rust() {
    awk -v file="$1" '
    function report(msg) {
        printf "%s:%d: %s\n", file, FNR, msg
        bad = 1
    }
    function allowed_de(name) {
        return name == "Desktop" || name == "App" || name == "Window" ||
               name == "Rect" || name == "Key"
    }
    function check_de(code,    rest, brace, inner, n, i, parts, name) {
        rest = code
        while ((i = index(rest, "rkos_de::")) > 0) {
            rest = substr(rest, i + 9)
            if (substr(rest, 1, 1) == "{") {
                brace = index(rest, "}")
                if (brace > 1) {
                    inner = substr(rest, 2, brace - 2)
                    n = split(inner, parts, ",")
                    for (i = 1; i <= n; i++) {
                        name = parts[i]
                        gsub(/^[ \t]+|[ \t]+$/, "", name)
                        sub(/:.*/, "", name)
                        if (name != "" && !allowed_de(name)) {
                            report("rkos_de::" name " is not in the allowed hosting API")
                        }
                    }
                }
            } else {
                name = rest
                sub(/[^A-Za-z0-9_].*/, "", name)
                if (name != "" && !allowed_de(name)) {
                    report("rkos_de::" name " is not in the allowed hosting API")
                }
            }
        }
    }
    BEGIN { inblock = 0 }
    {
        raw = $0
        line = $0
        out = ""
        i = 1
        n = length(line)
        while (i <= n) {
            if (inblock) {
                p = index(substr(line, i), "*/")
                if (p == 0) { i = n + 1 }
                else { i = i + p + 1; inblock = 0 }
            } else {
                p = index(substr(line, i), "/*")
                q = index(substr(line, i), "//")
                if (q > 0 && (p == 0 || q < p)) {
                    out = out substr(line, i, q - 1)
                    i = n + 1
                } else if (p > 0) {
                    out = out substr(line, i, p - 1)
                    i = i + p + 1
                    inblock = 1
                } else {
                    out = out substr(line, i)
                    i = n + 1
                }
            }
        }
        code = out
        if (code ~ /[^ \t]/) {
            if (code ~ /rkos_de|rkos_theme|rkos_compositor|rkos_bootsplash|rkos_gfx|rkos_app_abi/) {
                report("forbidden UI/graphics crate reference in the kernel")
            }
            if (code ~ /(^|[^A-Za-z0-9_])Palette([^A-Za-z0-9_]|$)/) {
                report("forbidden Palette reference in the kernel")
            }
            if (code ~ /(^|[^A-Za-z0-9_])Rgb([^A-Za-z0-9_]|$)/) {
                report("forbidden Rgb (theme type) reference in the kernel")
            }
            if (code ~ /rkos_bootsplash::(Palette|Color|Theme|palette|color)/) {
                report("rkos_bootsplash colour table referenced in the kernel")
            }
            check_de(code)
            base = file
            sub(/.*\//, "", base)
            if (raw !~ /LAYERING-ALLOW:/ &&
                code ~ /0x[0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f]([^0-9A-Fa-f]|$)/) {
                report("colour literal 0xRRGGBB in the kernel (move it to userland)")
            }
        }
    }
    END { exit bad }
    ' "$1" || bad=1
}

for f in $(find crates/kernel -path '*/target' -prune -o -type f -name '*.rs' -print); do
    scan_rust "$f"
done

# Cargo manifests: the compositor/theme crates must not be kernel dependencies.
for f in $(find crates/kernel -path '*/target' -prune -o -type f -name 'Cargo.toml' -print); do
    if grep -nE 'rkos-(de|theme|compositor|bootsplash|gfx|app-abi)|rkos_(de|theme|compositor|bootsplash|gfx|app_abi)' "$f" >/dev/null 2>&1; then
        grep -nE 'rkos-(de|theme|compositor|bootsplash|gfx|app-abi)|rkos_(de|theme|compositor|bootsplash|gfx|app_abi)' "$f" | sed "s|^|$f:|"
        bad=1
    fi
done

if [ "$bad" -eq 0 ]; then
    echo "LAYERING: OK"
    exit 0
fi
echo "LAYERING: FAIL"
exit 1
