#!/usr/bin/env bash
# Verify that the generated macOS VM artifacts still match scripts/vm-spec.sh.
#
# Compares:
#   * dist/rkos.utm.zip            -> rkos.utm/config.plist
#     (or build/utm-package/rkos.utm/config.plist)
#   * dist/rkos-qemu-mac.zip       -> run-qemu-mac.sh
#     (or build/utm-qemu-mac/run-qemu-mac.sh)
#
# Exit codes:
#   0  everything matches the spec
#   1  drift found (prints one "expected != actual" line per mismatch)
#   2  usage error
#   3  no generated artifacts found (run scripts/make-utm-bundle.sh first)
#
# The UTM reference export is not needed; only the spec and the generated
# artifacts are read.
#
# usage: scripts/check-vm-parity.sh [--config PATH] [--script PATH]
set -euo pipefail
cd "$(dirname "$0")/.."
. scripts/vm-spec.sh

CONFIG_SOURCES=()
SCRIPT_SOURCES=()
if [ -f build/utm-package/rkos.utm/config.plist ]; then
  CONFIG_SOURCES+=("build/utm-package/rkos.utm/config.plist")
fi
if [ -f dist/rkos.utm.zip ]; then
  CONFIG_SOURCES+=("dist/rkos.utm.zip")
fi
if [ -f build/utm-qemu-mac/run-qemu-mac.sh ]; then
  SCRIPT_SOURCES+=("build/utm-qemu-mac/run-qemu-mac.sh")
fi
if [ -f dist/rkos-qemu-mac.zip ]; then
  SCRIPT_SOURCES+=("dist/rkos-qemu-mac.zip")
fi

while [ $# -gt 0 ]; do
  case "$1" in
    --config) CONFIG_SOURCES=("${2:?--config needs a path}"); shift 2 ;;
    --script) SCRIPT_SOURCES=("${2:?--script needs a path}"); shift 2 ;;
    -h|--help) sed -n '2,19p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "check-vm-parity: unknown argument: $1" >&2; exit 2 ;;
  esac
done

if [ ${#CONFIG_SOURCES[@]} -eq 0 ] && [ ${#SCRIPT_SOURCES[@]} -eq 0 ]; then
  echo "vm-parity: SKIP: no generated VM artifacts (run scripts/make-utm-bundle.sh)" >&2
  exit 3
fi

export RKOS_VM_SPEC_MACHINE="$RKOS_VM_MACHINE"
export RKOS_VM_SPEC_CPU="$RKOS_VM_CPU"
export RKOS_VM_SPEC_ACCEL="$RKOS_VM_ACCEL"
export RKOS_VM_SPEC_RAM="$RKOS_VM_RAM_MIB"
export RKOS_VM_SPEC_SMP="$RKOS_VM_SMP"
export RKOS_VM_SPEC_DEVICES="${RKOS_VM_DEVICES[*]}"
export RKOS_VM_SPEC_DISPLAY="$RKOS_VM_DISPLAY_DEVICE"
export RKOS_VM_SPEC_SOUND="$RKOS_VM_SOUND_DEVICE"
export RKOS_VM_SPEC_UTM_DISPLAY="$RKOS_VM_UTM_DISPLAY_HARDWARE"
export RKOS_VM_SPEC_ESP_NAME="$RKOS_VM_ESP_NAME"
export RKOS_VM_SPEC_ESP_READONLY="$RKOS_VM_ESP_READONLY"
export RKOS_VM_SPEC_DATA_NAME="$RKOS_VM_DATA_NAME"
export RKOS_VM_SPEC_DATA_READONLY="$RKOS_VM_DATA_READONLY"
export RKOS_VM_SPEC_UTM_ESP_NAME="$RKOS_VM_UTM_ESP_NAME"
export RKOS_VM_SPEC_UTM_DATA_NAME="$RKOS_VM_UTM_DATA_NAME"
export RKOS_VM_SPEC_SERIAL="$RKOS_VM_SERIAL"
export RKOS_VM_SPEC_CONFIG_SOURCES
export RKOS_VM_SPEC_SCRIPT_SOURCES
RKOS_VM_SPEC_CONFIG_SOURCES="$(printf '%s\n' "${CONFIG_SOURCES[@]}")"
RKOS_VM_SPEC_SCRIPT_SOURCES="$(printf '%s\n' "${SCRIPT_SOURCES[@]}")"

exec python3 - <<'PY'
import os
import plistlib
import re
import shlex
import sys
import zipfile


def env(name):
    return os.environ["RKOS_VM_SPEC_" + name]


EXPECTED_DEVICES = env("DEVICES").split()
EXPECTED_DISPLAY = env("DISPLAY")
EXPECTED_SOUND = env("SOUND")
UTM_DISPLAY = env("UTM_DISPLAY")
ESP_NAME = env("ESP_NAME")
DATA_NAME = env("DATA_NAME")
UTM_ESP_NAME = env("UTM_ESP_NAME")
UTM_DATA_NAME = env("UTM_DATA_NAME")
ACCEL = env("ACCEL")
EXPECTED_ESP_RO = env("ESP_READONLY") == "1"
EXPECTED_DATA_RO = env("DATA_READONLY") == "1"

errors = []


def mismatch(source, area, expected, actual):
    errors.append(f"  {source}: {area}: expected {expected!r}, got {actual!r}")


def read_bundle_member(source, suffix):
    if source.endswith(".zip"):
        with zipfile.ZipFile(source) as archive:
            names = [n for n in archive.namelist() if n.endswith(suffix)]
            if not names:
                raise ValueError(f"{source} contains no {suffix}")
            return archive.read(names[0])
    with open(source, "rb") as handle:
        return handle.read()


def check_config(source):
    try:
        data = plistlib.loads(read_bundle_member(source, "config.plist"))
    except Exception as exc:  # noqa: BLE001 - report any unreadable artifact
        mismatch(source, "config.plist", "readable plist", str(exc))
        return

    system = data.get("System", {})
    qemu = data.get("QEMU", {})
    if system.get("Architecture") != "aarch64":
        mismatch(source, "Architecture", "aarch64", system.get("Architecture"))
    if system.get("Target") != env("MACHINE"):
        mismatch(source, "Machine", env("MACHINE"), system.get("Target"))
    if system.get("CPU") != env("CPU"):
        mismatch(source, "CPU", env("CPU"), system.get("CPU"))
    if int(system.get("MemorySize", -1)) != int(env("RAM")):
        mismatch(source, "RAM", env("RAM"), system.get("MemorySize"))
    if int(system.get("CPUCount", -1)) != int(env("SMP")):
        mismatch(source, "SMP", env("SMP"), system.get("CPUCount"))

    # Accel mapping: hvf -> Hypervisor=true; tcg,thread=multi -> false + ForceMulticore.
    if qemu.get("Hypervisor") is not ACCEL.startswith("hvf"):
        mismatch(source, "Accel", "%s (Hypervisor=%s)" % (ACCEL, ACCEL.startswith("hvf")),
                 "Hypervisor=%r" % (qemu.get("Hypervisor"),))
    if system.get("ForceMulticore") is not ("thread=multi" in ACCEL):
        mismatch(source, "Accel", "%s (ForceMulticore=%s)" % (ACCEL, "thread=multi" in ACCEL),
                 "ForceMulticore=%r" % (system.get("ForceMulticore"),))

    displays = data.get("Display") or []
    if len(displays) != 1:
        mismatch(source, "Display", "exactly one display", len(displays))
    elif displays[0].get("Hardware") != UTM_DISPLAY:
        mismatch(source, "Display", UTM_DISPLAY, displays[0].get("Hardware"))

    # Devices visible to the guest: Display + Sound + AdditionalArguments.
    actual_devices = []
    if displays:
        hardware = displays[0].get("Hardware")
        actual_devices.append(EXPECTED_DISPLAY if hardware == UTM_DISPLAY else hardware)
    sounds = data.get("Sound") or []
    if EXPECTED_SOUND in EXPECTED_DEVICES:
        if len(sounds) != 1:
            mismatch(source, "Sound", EXPECTED_SOUND, sounds or "no sound card")
        for sound in sounds:
            actual_devices.append(sound.get("Hardware"))
    elif sounds:
        for sound in sounds:
            actual_devices.append(sound.get("Hardware"))
    for argument in qemu.get("AdditionalArguments") or []:
        words = shlex.split(argument) if isinstance(argument, str) else list(argument)
        for index, word in enumerate(words):
            if word == "-device" and index + 1 < len(words):
                actual_devices.append(words[index + 1].split(",")[0])

    missing = [d for d in EXPECTED_DEVICES if d not in actual_devices]
    extra = [d for d in actual_devices if d not in EXPECTED_DEVICES]
    if missing:
        mismatch(source, "Devices", "all of " + " ".join(EXPECTED_DEVICES),
                 "missing " + " ".join(missing))
    if extra:
        mismatch(source, "Devices", "all of " + " ".join(EXPECTED_DEVICES),
                 "extra " + " ".join(str(d) for d in extra))

    drives = data.get("Drive") or []
    expected_drives = [
        (UTM_ESP_NAME, EXPECTED_ESP_RO),
        (UTM_DATA_NAME, EXPECTED_DATA_RO),
    ]
    if len(drives) != len(expected_drives):
        mismatch(source, "Drives", f"{len(expected_drives)} VirtIO disks", len(drives))
    for index, (name, readonly) in enumerate(expected_drives):
        if index >= len(drives):
            continue
        drive = drives[index]
        if drive.get("ImageName") != name:
            mismatch(source, f"Drive[{index}].ImageName", name, drive.get("ImageName"))
        if drive.get("Interface") != "VirtIO":
            mismatch(source, f"Drive[{index}].Interface", "VirtIO", drive.get("Interface"))
        if drive.get("ReadOnly") is not readonly:
            mismatch(source, f"Drive[{index}].ReadOnly", readonly, drive.get("ReadOnly"))

    serials = data.get("Serial") or []
    if not serials:
        mismatch(source, "Serial", "built-in terminal", "no serial device")
    else:
        serial = serials[0]
        if serial.get("Mode") != "Terminal":
            mismatch(source, "Serial.Mode", "Terminal", serial.get("Mode"))
        if serial.get("Target") != "Auto":
            mismatch(source, "Serial.Target", "Auto", serial.get("Target"))
        if not isinstance(serial.get("Terminal"), dict):
            mismatch(source, "Serial.Terminal", "terminal settings", serial.get("Terminal"))


ARRAY_HEADER = re.compile(r"^([A-Za-z_][A-Za-z0-9_]*)=\($", re.MULTILINE)
ARRAY_ONE_LINE = re.compile(r"^([A-Za-z_][A-Za-z0-9_]*)=\((.*)\)$", re.MULTILINE)


def shell_arrays(text):
    arrays = {}
    for match in ARRAY_ONE_LINE.finditer(text):
        arrays[match.group(1)] = shlex.split(match.group(2))
    for match in ARRAY_HEADER.finditer(text):
        start = match.end()
        end = text.find("\n)", start)
        if end < 0:
            continue
        tokens = []
        for line in text[start:end].splitlines():
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            tokens.extend(shlex.split(line))
        arrays[match.group(1)] = tokens
    return arrays


def opts(tokens, flag):
    return [tokens[i + 1] for i, token in enumerate(tokens[:-1]) if token == flag]


def check_script(source):
    try:
        text = read_bundle_member(source, "run-qemu-mac.sh").decode("utf-8", "replace")
    except Exception as exc:  # noqa: BLE001
        mismatch(source, "run-qemu-mac.sh", "readable generator output", str(exc))
        return

    arrays = shell_arrays(text)
    tokens = []
    for name in ("QEMU_ARGS", "AUDIODEV_ARGS"):
        tokens.extend(arrays.get(name, []))
    if not tokens:
        mismatch(source, "Arguments", "QEMU_ARGS block", "none found")
        return

    for flag, expected, area in (
        ("-M", env("MACHINE"), "Machine"),
        ("-cpu", env("CPU"), "CPU"),
        ("-accel", env("ACCEL"), "Accel"),
        ("-m", env("RAM"), "RAM"),
        ("-smp", env("SMP"), "SMP"),
    ):
        values = opts(tokens, flag)
        if values != [expected]:
            mismatch(source, area, expected, values or "missing")

    devices = []
    for index, token in enumerate(tokens[:-1]):
        if token == "-device":
            devices.append(tokens[index + 1].split(",")[0])
    missing = [d for d in EXPECTED_DEVICES if d not in devices]
    extra = [d for d in devices if d not in EXPECTED_DEVICES]
    if missing:
        mismatch(source, "Devices", "all of " + " ".join(EXPECTED_DEVICES),
                 "missing " + " ".join(missing))
    if extra:
        mismatch(source, "Devices", "all of " + " ".join(EXPECTED_DEVICES),
                 "extra " + " ".join(extra))

    virtio = []
    for index, token in enumerate(tokens[:-1]):
        if token != "-drive":
            continue
        fields = {}
        for part in tokens[index + 1].split(","):
            if "=" in part:
                key, value = part.split("=", 1)
                fields[key] = value
        if fields.get("if") == "virtio":
            virtio.append(fields)
    expected_drives = [
        (ESP_NAME, EXPECTED_ESP_RO),
        (DATA_NAME, EXPECTED_DATA_RO),
    ]
    if len(virtio) != len(expected_drives):
        mismatch(source, "Drives", f"{len(expected_drives)} virtio disks", len(virtio))
    for index, (name, readonly) in enumerate(expected_drives):
        if index >= len(virtio):
            continue
        drive = virtio[index]
        basename = os.path.basename(drive.get("file", ""))
        if basename != name:
            mismatch(source, f"Drive[{index}].file", name, basename)
        has_readonly = drive.get("readonly") in ("on", "true", "1")
        if has_readonly is not readonly:
            mismatch(source, f"Drive[{index}].readonly", readonly, drive.get("readonly"))

    serials = opts(tokens, "-serial")
    if serials != ["mon:stdio"]:
        mismatch(source, "Serial", "mon:stdio", serials or "missing")


config_sources = [s for s in env("CONFIG_SOURCES").splitlines() if s]
script_sources = [s for s in env("SCRIPT_SOURCES").splitlines() if s]
if not config_sources and not script_sources:
    print("vm-parity: SKIP: no generated VM artifacts (run scripts/make-utm-bundle.sh)", file=sys.stderr)
    raise SystemExit(3)

print("vm-parity: spec=scripts/vm-spec.sh")
for source in config_sources:
    print(f"vm-parity: config={source}")
    check_config(source)
for source in script_sources:
    print(f"vm-parity: script={source}")
    check_script(source)

if errors:
    print(f"vm-parity: FAIL: {len(errors)} mismatch(es)")
    for line in errors:
        print(line)
    raise SystemExit(1)

print("vm-parity: OK (" + ", ".join(config_sources + script_sources) + ")")
PY
