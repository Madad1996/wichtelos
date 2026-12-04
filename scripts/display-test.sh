#!/usr/bin/env bash
# Runtime display resolution test (ramfb; GOP is read-only).
#
# Run 1 (keyboard): boot ramfb at 1024x768, press F9, verify the serial log
#   `display: ramfb 1280x720 (neu gesetzt)` and a 1280x720 screenshot.
# Run 2 (config): boot with a FAT data disk whose /rkos/settings.conf sets
#   display_width=1280/display_height=720; the kernel applies it at boot and
#   the desktop presents at 1280x720.
# Run 3 (GOP): gop-bartest build without ramfb; the shared display path must
#   log `display: GOP 800x600 (fest)`, not write anything, and not crash.
#
# Artifacts: build/display/01-boot-1024x768.png, 02-f9-1280x720.png,
#            03-config-1280x720.png, serial-*.log, qemu-*.log.
#
# usage: scripts/display-test.sh [--no-build] [--timeout SEC] [--out DIR]
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

OUT=build/display
TIMEOUT=60
DO_BUILD=1
while [ $# -gt 0 ]; do
  case "$1" in
    --no-build) DO_BUILD=0; shift ;;
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    -h|--help) sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

mkdir -p "$OUT"
OUT_ABS="$(cd "$OUT" && pwd)"
TARGET_DEFAULT="$OUT_ABS/target-default"
TARGET_GOP="$OUT_ABS/target-gop"
KERNEL_DEFAULT="$TARGET_DEFAULT/aarch64-unknown-none/release/rkos-kernel"
KERNEL_GOP="$TARGET_GOP/aarch64-unknown-none/release/rkos-kernel"
IMG="$OUT_ABS/settings-disk.img"
CONF="$OUT_ABS/settings.conf"

if [ "$DO_BUILD" -eq 1 ]; then
  echo "== building default kernel =="
  if ! (cd crates/kernel/kernel-boot && CARGO_TARGET_DIR="$TARGET_DEFAULT" cargo build --release); then
    echo "FAIL: default kernel build" >&2
    exit 1
  fi
  echo "== building gop-bartest kernel =="
  if ! (cd crates/kernel/kernel-boot && CARGO_TARGET_DIR="$TARGET_GOP" cargo build --release --features gop-bartest); then
    echo "FAIL: gop-bartest kernel build" >&2
    exit 1
  fi
fi
[ -f "$KERNEL_DEFAULT" ] || { echo "FAIL: missing $KERNEL_DEFAULT (use --no-build only after a build)" >&2; exit 1; }
[ -f "$KERNEL_GOP" ] || { echo "FAIL: missing $KERNEL_GOP (use --no-build only after a build)" >&2; exit 1; }

# Data disk for the config boot: /rkos/settings.conf with 1280x720.
if command -v mkfs.vfat >/dev/null 2>&1; then MKFS=mkfs.vfat; else MKFS=mkfs.fat; fi
for tool in "$MKFS" mmd mcopy dd; do
  command -v "$tool" >/dev/null 2>&1 || { echo "FAIL: $tool missing (needed for the config boot)" >&2; exit 1; }
done
rm -f "$IMG"
dd if=/dev/zero of="$IMG" bs=1M count=32 status=none
"$MKFS" -F 32 -n RKOSDATA "$IMG" >/dev/null 2>&1 || { echo "FAIL: mkfs" >&2; exit 1; }
cat > "$CONF" <<'CONF'
display_width=1280
display_height=720
CONF
mmd -i "$IMG" ::/rkos >/dev/null 2>&1 || true
MTOOLS_SKIP_CHECK=1 mcopy -i "$IMG" "$CONF" ::/rkos/settings.conf >/dev/null 2>&1 || {
  echo "FAIL: could not seed /rkos/settings.conf" >&2; exit 1;
}

echo "== QEMU runs =="
python3 - "$OUT_ABS" "$KERNEL_DEFAULT" "$KERNEL_GOP" "$IMG" "$TIMEOUT" <<'PY'
import os, pathlib, signal, socket, struct, subprocess, sys, time

out = pathlib.Path(sys.argv[1])
kernel_default = pathlib.Path(sys.argv[2])
kernel_gop = pathlib.Path(sys.argv[3])
disk = pathlib.Path(sys.argv[4])
timeout = int(sys.argv[5])
root = pathlib.Path.cwd()
failures = []


def log(msg):
    print(msg, flush=True)


def read_serial(path):
    try:
        return pathlib.Path(path).read_bytes().replace(b"\x00", b"").replace(b"\r", b"").decode(
            "utf-8", "replace"
        )
    except FileNotFoundError:
        return ""


def wait_marker(proc, serial, needle, limit, label):
    deadline = time.time() + limit
    while time.time() < deadline:
        if needle in read_serial(serial):
            return True
        if proc.poll() is not None:
            break
        time.sleep(0.05)
    log(f"FAIL: {label}: marker {needle!r} not seen")
    failures.append(label)
    return False


def start(name, kernel, *, ramfb, keyboard, data_disk, monitor):
    serial = out / f"serial-{name}.log"
    serial.unlink(missing_ok=True)
    mon = out / f"monitor-{name}.sock"
    if mon.exists():
        mon.unlink()
    args = [
        str(root / "tools/qemu"),
        "-M", "virt",
        "-cpu", "cortex-a57",
        "-m", "1024",
        "-display", "none",
        "-serial", f"file:{serial}",
        "-monitor", f"unix:{mon},server,nowait" if monitor else "none",
        "-no-reboot",
        "-kernel", str(kernel),
    ]
    if ramfb:
        args += ["-device", "ramfb"]
    if keyboard:
        args += ["-device", "virtio-keyboard-device"]
    if data_disk:
        args += [
            "-drive", f"file={disk},if=none,id=data,format=raw",
            "-device", "virtio-blk-device,drive=data",
        ]
    qlog = open(out / f"qemu-{name}.log", "wb")
    proc = subprocess.Popen(
        args, cwd=root, stdout=qlog, stderr=subprocess.STDOUT, start_new_session=True
    )
    log(f"qemu {name}: pid {proc.pid}")
    return proc, serial, mon


def stop(proc):
    try:
        os.killpg(proc.pid, signal.SIGTERM)
    except ProcessLookupError:
        pass
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        proc.wait(timeout=5)


def connect_monitor(mon):
    for _ in range(100):
        try:
            sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            sock.settimeout(3)
            sock.connect(str(mon))
            sock.settimeout(1)
            return sock
        except OSError:
            time.sleep(0.05)
    return None


def hmp(sock, command, wait=0.2):
    if sock is None:
        return
    sock.sendall(command.encode() + b"\n")
    time.sleep(wait)
    try:
        sock.recv(65536)
    except OSError:
        pass


def ppm_size(path):
    try:
        data = pathlib.Path(path).read_bytes()
    except FileNotFoundError:
        return None
    # P6\n<width> <height>\n255\n
    parts = data[:64].split()
    if len(parts) < 3 or parts[0] != b"P6":
        return None
    try:
        return int(parts[1]), int(parts[2])
    except ValueError:
        return None


def screendump(sock, name, want):
    path = out / name
    path.unlink(missing_ok=True)
    hmp(sock, f"screendump {path}", wait=0.4)
    for _ in range(60):
        size = ppm_size(path)
        if size is not None:
            break
        time.sleep(0.05)
    size = ppm_size(path)
    if size != want:
        log(f"FAIL: {name}: PPM size {size}, expected {want}")
        failures.append(name)
        return False
    log(f"screenshot {name}: {size[0]}x{size[1]}")
    return True


def no_exception(name, serial):
    text = read_serial(serial)
    if "EXCEPTION:" in text:
        log(f"FAIL: {name}: exception in serial log")
        failures.append(name + "-exception")
        return False
    return True


# -- run 1: keyboard F9 -------------------------------------------------------
proc, serial, mon = start(
    "keyboard", kernel_default, ramfb=True, keyboard=True, data_disk=False, monitor=True
)
try:
    if wait_marker(proc, serial, "desktop: first frame presented", timeout, "keyboard-desktop"):
        sock = connect_monitor(mon)
        if sock is None:
            log("FAIL: keyboard: monitor connect")
            failures.append("keyboard-monitor")
        else:
            screendump(sock, "01-boot-1024x768.ppm", (1024, 768))
            hmp(sock, "sendkey f9", wait=0.3)
            if wait_marker(
                proc, serial, "display: ramfb 1280x720 (neu gesetzt)", 10, "keyboard-mode"
            ):
                wait_marker(proc, serial, "de: compositor 1280x720", 10, "keyboard-compositor")
                time.sleep(0.5)
                screendump(sock, "02-f9-1280x720.ppm", (1280, 720))
                if "desktop: first frame presented" not in read_serial(serial):
                    failures.append("keyboard-no-desktop")
            sock.close()
    no_exception("keyboard", serial)
finally:
    stop(proc)

# -- run 2: config boot -------------------------------------------------------
proc, serial, mon = start(
    "config", kernel_default, ramfb=True, keyboard=True, data_disk=True, monitor=True
)
try:
    if wait_marker(
        proc, serial, "display: ramfb 1280x720 (neu gesetzt)", timeout, "config-mode"
    ):
        if wait_marker(
            proc, serial, "desktop: first frame presented", timeout, "config-desktop"
        ):
            # Let QEMU refresh the re-created ramfb surface before screendump.
            time.sleep(0.8)
            sock = connect_monitor(mon)
            if sock is None:
                log("FAIL: config: monitor connect")
                failures.append("config-monitor")
            else:
                screendump(sock, "03-config-1280x720.ppm", (1280, 720))
                sock.close()
            text = read_serial(serial)
            if "settings: geladen von /disk/rkos/settings.conf" not in text:
                log("FAIL: config: settings file was not loaded")
                failures.append("config-settings")
            if "desktop: presentation via rkos-de (1280x720" not in text:
                log("FAIL: config: desktop did not present at 1280x720")
                failures.append("config-presentation")
    no_exception("config", serial)
finally:
    stop(proc)

# -- run 3: GOP is fixed ------------------------------------------------------
proc, serial, mon = start(
    "gop", kernel_gop, ramfb=False, keyboard=False, data_disk=False, monitor=False
)
try:
    if wait_marker(proc, serial, "display: GOP 800x600 (fest)", timeout, "gop-mode"):
        wait_marker(proc, serial, "rkos> shell ready", timeout, "gop-shell")
        text = read_serial(serial)
        if "gop-bartest: BAR map + BGRX + cache-skip OK" not in text:
            log("FAIL: gop: gop-bartest did not pass")
            failures.append("gop-bartest")
    no_exception("gop", serial)
finally:
    stop(proc)

if failures:
    log("RESULT: FAIL - " + ", ".join(failures))
    sys.exit(1)
log("RESULT: PASS - ramfb F9 1024x768 -> 1280x720, config boot 1280x720, GOP fixed/no crash")
PY
RC=$?
if [ "$RC" -ne 0 ]; then
  echo "FAIL: display test" >&2
  exit 1
fi

# PNGs for the report; PPM remains the source of truth.
if command -v magick >/dev/null 2>&1; then CONVERT=magick; elif command -v convert >/dev/null 2>&1; then CONVERT=convert; else CONVERT=""; fi
if [ -n "$CONVERT" ]; then
  for name in 01-boot-1024x768 02-f9-1280x720 03-config-1280x720; do
    [ -f "$OUT_ABS/$name.ppm" ] && "$CONVERT" "$OUT_ABS/$name.ppm" "$OUT_ABS/$name.png"
  done
fi

echo "screenshots: $OUT_ABS/01-boot-1024x768.png, 02-f9-1280x720.png, 03-config-1280x720.png"
echo "PASS: display modes (ramfb runtime + config boot + GOP read-only)"
