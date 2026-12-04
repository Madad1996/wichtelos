#!/usr/bin/env bash
# Boot splash test WITHOUT artificial delays in the default kernel.
#
#   * Default build: no splash holds at all. The test captures the splash via
#     HMP `stop` right after the first splash marker, then lets the normal boot
#     continue and captures the desktop. `bootsplash: desktop at X ms` proves
#     the fast boot path.
#   * A second, explicitly test-only build with `--features splash-hold` adds
#     deterministic stage holds and is used for the early/mid stage screenshots.
#     Its `bootsplash: desktop at Y ms` is compared with X (X << Y).
#   * A third boot without ramfb/GOP verifies that the splash is skipped and the
#     UART shell still works.
#
# usage: scripts/bootsplash-test.sh [--timeout SEC] [--out DIR] [--no-build]
#
# Artifacts (default build/bootsplash/):
#   serial-default.log / serial-no-hold.log / serial-hold.log / serial-uart.log
#   01-no-hold-splash.ppm/.png   default kernel, HMP stop at the first marker
#   02-early-hold.ppm/.png       splash-hold build, stage 2
#   03-mid-hold.ppm/.png         splash-hold build, stage 4
#   04-desktop.ppm/.png          default kernel after the first desktop frame
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

OUT="build/bootsplash"
TIMEOUT=120
DO_BUILD=1

while [ $# -gt 0 ]; do
  case "$1" in
    --timeout) TIMEOUT="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --no-build) DO_BUILD=0; shift ;;
    -h|--help)
      sed -n '2,22p' "$0" | sed 's/^# \{0,1\}//'
      exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 2 ;;
  esac
done

ROOT="$(pwd)"
TARGET_DEFAULT="$ROOT/$OUT/target-default"
TARGET_HOLD="$ROOT/$OUT/target-hold"
DEFAULT_KERNEL="$TARGET_DEFAULT/aarch64-unknown-none/release/rkos-kernel"
HOLD_KERNEL="$TARGET_HOLD/aarch64-unknown-none/release/rkos-kernel"

if [ "$DO_BUILD" -eq 1 ]; then
  echo "building default kernel (no splash holds) ..."
  if ! (cd crates/kernel/kernel-boot && CARGO_TARGET_DIR="$TARGET_DEFAULT" cargo build --release); then
    echo "FAIL: default kernel build failed" >&2
    exit 1
  fi
  echo "building splash-hold test kernel ..."
  if ! (cd crates/kernel/kernel-boot && CARGO_TARGET_DIR="$TARGET_HOLD" cargo build --release --features splash-hold); then
    echo "FAIL: splash-hold test kernel build failed" >&2
    exit 1
  fi
fi
for k in "$DEFAULT_KERNEL" "$HOLD_KERNEL"; do
  if [ ! -f "$k" ]; then
    echo "FAIL: kernel ELF missing: $k (run without --no-build)" >&2
    exit 1
  fi
done

mkdir -p "$OUT"

python3 - "$DEFAULT_KERNEL" "$HOLD_KERNEL" "$OUT" "$TIMEOUT" <<'PY'
import os
import pathlib
import re
import signal
import socket
import struct
import subprocess
import sys
import time
import zlib

default_kernel = pathlib.Path(sys.argv[1]).resolve()
hold_kernel = pathlib.Path(sys.argv[2]).resolve()
out = pathlib.Path(sys.argv[3]).resolve()
timeout = float(sys.argv[4])
root = pathlib.Path.cwd()
qemu = root / "tools/qemu"
out.mkdir(parents=True, exist_ok=True)

serial_default = out / "serial-default.log"
serial_no_hold = out / "serial-no-hold.log"
serial_hold = out / "serial-hold.log"
serial_uart = out / "serial-uart.log"
qemu_default_log = out / "qemu-default.log"
qemu_no_hold_log = out / "qemu-no-hold.log"
qemu_hold_log = out / "qemu-hold.log"
qemu_uart_log = out / "qemu-uart.log"
monitor_default = out / "monitor-default.sock"
monitor_no_hold = out / "monitor-no-hold.sock"
monitor_hold = out / "monitor-hold.sock"

no_hold_ppm = out / "01-no-hold-splash.ppm"
early_ppm = out / "02-early-hold.ppm"
mid_ppm = out / "03-mid-hold.ppm"
desktop_ppm = out / "04-desktop.ppm"


def cleanup(proc):
    if proc is None:
        return
    try:
        os.killpg(proc.pid, signal.SIGTERM)
    except OSError:
        pass
    try:
        proc.wait(timeout=5)
    except Exception:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except OSError:
            pass
        try:
            proc.wait(timeout=3)
        except Exception:
            pass


def read_serial(path):
    try:
        return path.read_text(errors="replace").replace("\r", "")
    except Exception:
        return ""


def tail(text, lines=30):
    return "\n".join(text.splitlines()[-lines:])


def wait_for(proc, path, needle, deadline, label, poll=0.03):
    while time.time() < deadline:
        text = read_serial(path)
        if needle in text:
            return text
        if proc.poll() is not None:
            raise RuntimeError(f"QEMU exited while waiting for {label}; serial tail:\n" + tail(text))
        time.sleep(poll)
    raise TimeoutError(f"timeout waiting for {label}; serial tail:\n" + tail(read_serial(path)))


def start_qemu(kernel, serial, log_path, monitor=None, keyboard=True, ramfb=True):
    for path in (serial, log_path):
        try:
            path.unlink()
        except FileNotFoundError:
            pass
    if monitor is not None:
        try:
            monitor.unlink()
        except FileNotFoundError:
            pass
    args = [
        str(qemu), "-M", "virt", "-cpu", "cortex-a57", "-m", "1024",
        "-display", "none",
    ]
    if ramfb:
        args += ["-device", "ramfb"]
    if keyboard:
        args += ["-device", "virtio-keyboard-device"]
    args += ["-serial", f"file:{serial}"]
    if monitor is not None:
        args += ["-monitor", f"unix:{monitor},server,nowait"]
    else:
        args += ["-monitor", "none"]
    args += ["-no-reboot", "-kernel", str(kernel)]
    with open(log_path, "wb") as log:
        proc = subprocess.Popen(
            args,
            cwd=str(root),
            stdin=subprocess.DEVNULL,
            stdout=log,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
    return proc


def connect_monitor(path, timeout_s=5.0):
    deadline = time.time() + timeout_s
    last = None
    while time.time() < deadline:
        try:
            sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            sock.settimeout(3.0)
            sock.connect(str(path.resolve()))
            return sock
        except OSError as exc:
            last = exc
            time.sleep(0.02)
    raise RuntimeError(f"monitor socket not reachable ({path}): {last}")


def wait_for_screendump(ppm):
    for _ in range(60):
        if ppm.exists() and ppm.stat().st_size > 100:
            return
        time.sleep(0.05)
    raise RuntimeError(f"screendump file did not appear: {ppm}")


def screendump_on(sock, ppm):
    path = ppm.resolve()
    try:
        path.unlink()
    except FileNotFoundError:
        pass
    sock.sendall(f"screendump {path}\n".encode())
    time.sleep(0.3)
    try:
        sock.recv(65536)
    except OSError:
        pass
    wait_for_screendump(path)


def screendump(monitor, ppm):
    sock = connect_monitor(monitor)
    try:
        screendump_on(sock, ppm)
    finally:
        sock.close()


def run_default_desktop():
    """Normal no-hold boot: measure X and capture the desktop."""
    proc = start_qemu(default_kernel, serial_default, qemu_default_log, monitor_default, keyboard=True)
    try:
        deadline = time.time() + timeout
        wait_for(proc, serial_default, "desktop: compositor first frame", deadline, "desktop frame")
        time.sleep(1.0)
        screendump(monitor_default, desktop_ppm)
        text = read_serial(serial_default)
        match = re.search(r"bootsplash: desktop at (\d+) ms", text)
        return text, int(match.group(1)) if match else None
    finally:
        cleanup(proc)


def run_no_hold_splash():
    """Default no-hold boot, paused via HMP right after the first splash marker."""
    proc = start_qemu(default_kernel, serial_no_hold, qemu_no_hold_log, monitor_no_hold, keyboard=True)
    try:
        deadline = time.time() + timeout
        sock = connect_monitor(monitor_no_hold)
        try:
            wait_for(
                proc,
                serial_no_hold,
                "bootsplash: stage 2",
                deadline,
                "no-hold splash stage 2",
                poll=0.002,
            )
            sock.sendall(b"stop\n")
            time.sleep(0.1)
            try:
                sock.recv(65536)
            except OSError:
                pass
            screendump_on(sock, no_hold_ppm)
        finally:
            sock.close()
        return read_serial(serial_no_hold)
    finally:
        cleanup(proc)


def run_hold():
    """Explicit splash-hold test build: deterministic early/mid screenshots."""
    proc = start_qemu(hold_kernel, serial_hold, qemu_hold_log, monitor_hold, keyboard=True)
    try:
        deadline = time.time() + timeout
        wait_for(proc, serial_hold, "bootsplash: stage 2", deadline, "hold stage 2")
        screendump(monitor_hold, early_ppm)
        wait_for(proc, serial_hold, "bootsplash: stage 4", deadline, "hold stage 4")
        screendump(monitor_hold, mid_ppm)
        wait_for(proc, serial_hold, "desktop: compositor first frame", deadline, "hold desktop")
        text = read_serial(serial_hold)
        match = re.search(r"bootsplash: desktop at (\d+) ms", text)
        return text, int(match.group(1)) if match else None
    finally:
        cleanup(proc)


def run_uart():
    """Default no-hold boot without any framebuffer."""
    proc = start_qemu(default_kernel, serial_uart, qemu_uart_log, monitor=None, keyboard=False, ramfb=False)
    try:
        deadline = time.time() + timeout
        wait_for(proc, serial_uart, "rkos> shell ready", deadline, "UART shell")
        return read_serial(serial_uart)
    finally:
        cleanup(proc)


# ---------------------------------------------------------------- PPM/PNG ---
def read_ppm(path):
    data = path.read_bytes()
    if not data.startswith(b"P6"):
        raise ValueError(f"{path}: not a binary P6 PPM")
    pos = 2
    fields = []
    while len(fields) < 3:
        while pos < len(data) and data[pos:pos + 1].isspace():
            pos += 1
        if data[pos:pos + 1] == b"#":
            while pos < len(data) and data[pos:pos + 1] != b"\n":
                pos += 1
            continue
        start = pos
        while pos < len(data) and not data[pos:pos + 1].isspace():
            pos += 1
        fields.append(int(data[start:pos]))
    pos += 1
    width, height, maxval = fields
    if maxval != 255:
        raise ValueError("unsupported PPM maxval")
    pixels = data[pos:pos + width * height * 3]
    stride = width * 3
    rows = [pixels[y * stride:(y + 1) * stride] for y in range(height)]
    return width, height, rows


def png_chunk(kind, body):
    return struct.pack(">I", len(body)) + kind + body + struct.pack(
        ">I", zlib.crc32(kind + body) & 0xFFFFFFFF
    )


def write_png(path, width, height, rows):
    raw = bytearray()
    for row in rows:
        raw.append(0)
        raw.extend(row)
    png = (
        b"\x89PNG\r\n\x1a\n"
        + png_chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
        + png_chunk(b"IDAT", zlib.compress(bytes(raw), 6))
        + png_chunk(b"IEND", b"")
    )
    path.write_bytes(png)


def read_png(path):
    data = path.read_bytes()
    if data[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError("not a PNG")
    pos = 8
    width = height = None
    idat = b""
    while pos + 12 <= len(data):
        (length,) = struct.unpack(">I", data[pos:pos + 4])
        kind = data[pos + 4:pos + 8]
        body = data[pos + 8:pos + 8 + length]
        pos += 12 + length
        if kind == b"IHDR":
            width, height, depth, ctype, comp, filt, interlace = struct.unpack(
                ">IIBBBBB", body
            )
            if depth != 8 or ctype != 2 or interlace != 0:
                raise ValueError("expected 8-bit RGB non-interlaced PNG")
        elif kind == b"IDAT":
            idat += body
        elif kind == b"IEND":
            break
    raw = zlib.decompress(idat)

    def paeth(a, b, c):
        p = a + b - c
        pa = abs(p - a)
        pb = abs(p - b)
        pc = abs(p - c)
        if pa <= pb and pa <= pc:
            return a
        return b if pb <= pc else c

    stride = width * 3
    rows = []
    prev = bytearray(stride)
    offset = 0
    for _ in range(height):
        ftype = raw[offset]
        offset += 1
        line = bytearray(raw[offset:offset + stride])
        offset += stride
        if ftype == 1:
            for i in range(3, stride):
                line[i] = (line[i] + line[i - 3]) & 0xFF
        elif ftype == 2:
            for i in range(stride):
                line[i] = (line[i] + prev[i]) & 0xFF
        elif ftype == 3:
            for i in range(stride):
                a = line[i - 3] if i >= 3 else 0
                line[i] = (line[i] + ((a + prev[i]) >> 1)) & 0xFF
        elif ftype == 4:
            for i in range(stride):
                a = line[i - 3] if i >= 3 else 0
                b = prev[i]
                c = prev[i - 3] if i >= 3 else 0
                line[i] = (line[i] + paeth(a, b, c)) & 0xFF
        elif ftype != 0:
            raise ValueError(f"unsupported PNG filter {ftype}")
        rows.append(bytes(line))
        prev = line
    return width, height, rows


def stats(width, height, rows):
    nb = bright = green = cyan = 0
    colors = set()
    for y in range(height):
        row = rows[y]
        for x in range(width):
            i = x * 3
            r, g, b = row[i], row[i + 1], row[i + 2]
            m = max(r, g, b)
            if m >= 24:
                nb += 1
            if m >= 200:
                bright += 1
            if g >= 150 and g > r + 40 and g > b + 20:
                green += 1
            if b >= 140 and g >= 120 and r < 120:
                cyan += 1
            if (x & 3) == 0 and (y & 3) == 0:
                colors.add((r << 16) | (g << 8) | b)
    total = width * height
    return {
        "width": width,
        "height": height,
        "non_black": nb / total,
        "bright": bright / total,
        "green": green,
        "cyan": cyan,
        "distinct": len(colors),
        "rows": rows,
    }


def diff_pixels(a, b, step=2):
    width = a["width"]
    height = a["height"]
    if (b["width"], b["height"]) != (width, height):
        return width * height
    count = 0
    for y in range(0, height, step):
        ra = a["rows"][y]
        rb = b["rows"][y]
        for x in range(0, width, step):
            i = x * 3
            if ra[i:i + 3] != rb[i:i + 3]:
                count += 1
    return count


def load_shot(name, ppm):
    width, height, rows = read_ppm(ppm)
    png = ppm.with_suffix(".png")
    write_png(png, width, height, rows)
    png_w, png_h, png_rows = read_png(png)
    info = stats(png_w, png_h, png_rows)
    info["png"] = png
    info["ppm"] = ppm
    info["name"] = name
    return info


failures = []
try:
    default_text, default_ms = run_default_desktop()
    no_hold_text = run_no_hold_splash()
    hold_text, hold_ms = run_hold()
    uart_text = run_uart()
except Exception as exc:
    print(f"FAIL: run: {exc}", file=sys.stderr)
    sys.exit(1)

try:
    no_hold = load_shot("no-hold splash", no_hold_ppm)
    early = load_shot("early (splash-hold)", early_ppm)
    mid = load_shot("mid (splash-hold)", mid_ppm)
    desktop = load_shot("desktop", desktop_ppm)
except Exception as exc:
    print(f"FAIL: image conversion: {exc}", file=sys.stderr)
    sys.exit(1)

for info in (no_hold, early, mid, desktop):
    print(
        f"{info['name']:22s}: {info['width']}x{info['height']} "
        f"non-black {info['non_black']:.1%}, bright {info['bright']:.1%}, "
        f"distinct {info['distinct']}, green {info['green']} px  -> {info['png']}"
    )

early_mid_diff = diff_pixels(early, mid)
mid_desktop_diff = diff_pixels(mid, desktop)
print(f"stage diff early/mid (hold build): {early_mid_diff} sampled pixels")
print(f"stage diff mid/desktop: {mid_desktop_diff} sampled pixels")
if default_ms is not None:
    print(f"boot WITHOUT holds: {default_ms} ms (default kernel)")
if hold_ms is not None:
    print(f"boot WITH splash-hold: {hold_ms} ms (test-only build)")
if default_ms is not None and hold_ms is not None:
    print(f"measured saving: {hold_ms - default_ms} ms")

for name in ("no-hold splash", "early (splash-hold)", "mid (splash-hold)"):
    info = {"no-hold splash": no_hold, "early (splash-hold)": early, "mid (splash-hold)": mid}[name]
    if (info["width"], info["height"]) != (1024, 768):
        failures.append(f"{name}: unexpected size {info['width']}x{info['height']}")
    if info["green"] < 1000:
        failures.append(f"{name}: logo/green accents missing ({info['green']} px)")
    if info["distinct"] < 16:
        failures.append(f"{name}: frame too flat ({info['distinct']} colours)")
    if info["non_black"] < 0.40 or info["non_black"] > 0.90:
        failures.append(f"{name}: unexpected brightness ({info['non_black']:.1%} non-black)")
if early_mid_diff < 500:
    failures.append(f"early/mid splash look identical ({early_mid_diff} sampled px)")

if (desktop["width"], desktop["height"]) != (1024, 768):
    failures.append(f"desktop: unexpected size {desktop['width']}x{desktop['height']}")
if mid_desktop_diff < 5000:
    failures.append(f"last screenshot is still the splash ({mid_desktop_diff} sampled px differ)")
if desktop["distinct"] < 8:
    failures.append(f"desktop: frame too flat ({desktop['distinct']} colours)")
if desktop["non_black"] < 0.80:
    failures.append(f"desktop: frame too dark ({desktop['non_black']:.1%} non-black)")

if "desktop: compositor first frame" not in default_text:
    failures.append("default run: desktop first-frame marker missing")
for stage in range(6):
    if f"bootsplash: stage {stage} " not in default_text:
        failures.append(f"default run: stage {stage} marker missing")
if "EXCEPTION:" in default_text:
    failures.append("default run hit an exception")
if "bootsplash: stage 2" not in no_hold_text:
    failures.append("no-hold run: splash stage 2 marker missing")
if "EXCEPTION:" in no_hold_text:
    failures.append("no-hold run hit an exception")
for stage in range(6):
    if f"bootsplash: stage {stage} " not in hold_text:
        failures.append(f"hold run: stage {stage} marker missing")
if "desktop: compositor first frame" not in hold_text:
    failures.append("hold run: desktop first-frame marker missing")
if "EXCEPTION:" in hold_text:
    failures.append("hold run hit an exception")

if default_ms is None:
    failures.append("default run: bootsplash desktop-time marker missing")
else:
    if default_ms >= 500:
        failures.append(f"default boot still slow ({default_ms} ms) - holds not removed?")
if hold_ms is None:
    failures.append("hold run: bootsplash desktop-time marker missing")
if default_ms is not None and hold_ms is not None and default_ms + 500 >= hold_ms:
    failures.append(
        f"boot time did not drop as expected (default {default_ms} ms vs hold {hold_ms} ms)"
    )

if "rkos> shell ready" not in uart_text:
    failures.append("UART-only boot did not reach the shell")
if "EXCEPTION:" in uart_text:
    failures.append("UART-only boot hit an exception")
if "bootsplash: no framebuffer" not in uart_text:
    failures.append("UART-only boot did not log the skipped splash")
if "bootsplash: stage" in uart_text:
    failures.append("UART-only boot unexpectedly drew splash stages")

if failures:
    print("")
    for failure in failures:
        print(f"FAIL: {failure}", file=sys.stderr)
    print("----- default serial tail -----", file=sys.stderr)
    print(tail(default_text), file=sys.stderr)
    print("----- hold serial tail -----", file=sys.stderr)
    print(tail(hold_text), file=sys.stderr)
    print("----- UART serial tail -----", file=sys.stderr)
    print(tail(uart_text), file=sys.stderr)
    sys.exit(1)

print("")
print("RESULT: PASS - no artificial holds in the default boot; splash, desktop and UART-only verified")
PY
RC=$?
if [ "$RC" -ne 0 ]; then
  echo "FAIL: bootsplash test failed (see above)" >&2
  exit 1
fi

echo "PASS: boot splash without artificial holds (default $OUT/target-default) + splash-hold screenshots in $OUT/"
