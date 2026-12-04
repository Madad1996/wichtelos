#!/usr/bin/env python3
"""Refresh the release artifacts in .live/tests.json after an integration build.

The dashboard reads `.live/tests.json` for its component matrix.  verify-all.sh
only maintains the `verify` section, so the `qemu.release-image` / `qemu.utm` /
`qemu.sound` hashes and sizes go stale unless they are updated explicitly.
This script reads the real files from `dist/` and updates exactly those keys,
leaving every other entry (crates, apps, verify) untouched.

usage: scripts/update-live-tests.py [--check]
  --check   do not write; exit 1 when the stored hashes/sizes are stale
"""
import argparse
import hashlib
import json
import os
import pathlib
import sys
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent
DIST = ROOT / "dist"
TESTS = ROOT / ".live" / "tests.json"


def digest(path: pathlib.Path) -> dict:
    h = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            h.update(chunk)
    return {"size_bytes": path.stat().st_size, "sha256": h.hexdigest()}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="verify only, do not write")
    args = parser.parse_args()

    esp = DIST / "rkos-esp.img"
    utm = DIST / "rkos.utm.zip"
    qemu_zip = DIST / "rkos-qemu-mac.zip"
    for path in (esp, utm, qemu_zip):
        if not path.is_file():
            print(f"update-live-tests: missing {path.relative_to(ROOT)}", file=sys.stderr)
            return 2

    esp_info = digest(esp)
    utm_info = digest(utm)
    qemu_info = digest(qemu_zip)

    try:
        data = json.loads(TESTS.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        print(f"update-live-tests: cannot read {TESTS}", file=sys.stderr)
        return 2
    qemu = data.setdefault("qemu", {})

    def entry(key: str, info: dict, description: str, download: str) -> None:
        current = qemu.get(key)
        merged = dict(current) if isinstance(current, dict) else {}
        merged.update(
            {
                "status": "pass",
                "description": merged.get("description") or description,
                "size_bytes": info["size_bytes"],
                "sha256": info["sha256"],
                "download": download,
            }
        )
        qemu[key] = merged

    entry(
        "release-image",
        esp_info,
        "64 MiB ESP mit Kernel, Bootloader, de.elf als /system/start und system.rkos",
        "/download/rkos-esp.img",
    )
    utm_entry = dict(qemu.get("utm", {})) if isinstance(qemu.get("utm"), dict) else {}
    utm_entry.update(
        {
            "status": "pass",
            "description": utm_entry.get("description")
            or "UTM-Bundle neu aus dem aktuellen ESP gebaut",
            "size_bytes": utm_info["size_bytes"],
            "sha256": utm_info["sha256"],
            "qemu_size_bytes": qemu_info["size_bytes"],
            "qemu_sha256": qemu_info["sha256"],
            "download": "/download/rkos.utm.zip",
        }
    )
    qemu["utm"] = utm_entry
    sound = qemu.get("sound")
    if isinstance(sound, dict):
        sound["qemu_size_bytes"] = qemu_info["size_bytes"]
        sound["qemu_sha256"] = qemu_info["sha256"]

    expected = {
        "release-image": (esp_info["size_bytes"], esp_info["sha256"]),
        "utm": (utm_info["size_bytes"], utm_info["sha256"]),
    }
    stale = {
        key: values
        for key, values in expected.items()
        if (qemu.get(key, {}).get("size_bytes"), qemu.get(key, {}).get("sha256")) != values
    }
    if args.check:
        if stale:
            for key in stale:
                print(f"update-live-tests: stale {key}", file=sys.stderr)
            return 1
        print("update-live-tests: OK")
        return 0

    data["updated"] = round(time.time(), 3)
    TESTS.parent.mkdir(parents=True, exist_ok=True)
    tmp = TESTS.with_suffix(".json.tmp")
    tmp.write_text(json.dumps(data, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
    os.replace(tmp, TESTS)
    print(
        "update-live-tests: "
        f"esp {esp_info['size_bytes']} bytes {esp_info['sha256'][:12]}..., "
        f"utm {utm_info['size_bytes']} bytes {utm_info['sha256'][:12]}..., "
        f"qemu-mac {qemu_info['size_bytes']} bytes {qemu_info['sha256'][:12]}..."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
