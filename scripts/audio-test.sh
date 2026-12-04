#!/usr/bin/env bash
# End-to-end /dev/snd acceptance: userland writes 200 ms 440 Hz + 200 ms
# 660 Hz to /dev/snd; QEMU's WAV backend records the virtio-snd stream.
#
# The kernel exposes only the PCM sink (no mixer, no sound catalogue). The
# test binary is the only writer; the WAV check verifies duration/RMS/peak and
# the two frequency sections.
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"

OUT=build/audiotest
OUT_ABS="$(cd "$OUT" 2>/dev/null && pwd || (mkdir -p "$OUT" && cd "$OUT" && pwd))"
TARGET="$OUT_ABS/target"
SERIAL="$OUT/serial.log"
MON="$OUT/qmp.sock"
QLOG="$OUT/qemu.log"
WAV="$OUT/audio.wav"
mkdir -p "$OUT"

echo "== building snd-test (userland) =="
rustc --target aarch64-unknown-linux-musl -O -C panic=abort -C strip=symbols \
  -C linker=aarch64-linux-gnu-gcc -o "$OUT/snd-test" \
  crates/usermode/testdata/snd-test.rs || exit 1

echo "== building kernel with --features linux-abi =="
(cd crates/kernel/kernel-boot && CARGO_TARGET_DIR="$TARGET" cargo build --release --features linux-abi) || exit 1
KERNEL="$TARGET/aarch64-unknown-none/release/rkos-kernel"
EFI=crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi

rm -rf "$OUT/root"; mkdir -p "$OUT/root/system"
cp "$OUT/snd-test" "$OUT/root/system/start"
(cd crates/pkg && cargo build --release --quiet --bin rkos-pkg-build) || exit 1
crates/pkg/target/release/rkos-pkg-build --out "$OUT/system.rkos" "$OUT/root" || exit 1
scripts/build-esp.sh "$EFI" "$OUT/esp.img" 64 "$KERNEL" "$OUT/system.rkos" >/dev/null || exit 1

if [ ! -f build/linux-abi/vars.fd ]; then
  mkdir -p build/linux-abi
  cp tools/firmware/AAVMF_VARS.fd build/linux-abi/vars.fd
fi
rm -f "$SERIAL" "$MON" "$QLOG" "$WAV"
echo "== booting $KERNEL (virtio-snd -> WAV backend) =="
timeout 90 tools/qemu -M virt -cpu cortex-a57 -smp 2 -m 4096 \
  -display none -serial "file:$SERIAL" -qmp "unix:$MON,server,nowait" \
  -device ramfb -device virtio-keyboard-device -device virtio-tablet-device \
  -audiodev "wav,id=snd,path=$WAV" \
  -device "virtio-sound-device,audiodev=snd,streams=1" \
  -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
  -drive if=pflash,format=raw,unit=1,file=build/linux-abi/vars.fd \
  -drive format=raw,file="$OUT/esp.img",if=none,id=esp,readonly=on \
  -device virtio-blk-device,drive=esp < /dev/null >"$QLOG" 2>&1 &
QPID=$!

OK=0
for _ in $(seq 1 60); do
  sleep 1
  if grep -aqF "snd-test: OK" "$SERIAL" 2>/dev/null; then OK=1; break; fi
  if grep -aqF "snd-test: FAIL" "$SERIAL" 2>/dev/null; then break; fi
done
sleep 1
python3 - "$MON" <<'PY' 2>/dev/null || true
import json, socket, sys, time
for _ in range(20):
    try:
        s = socket.socket(socket.AF_UNIX); s.connect(sys.argv[1]); break
    except OSError:
        time.sleep(0.2)
else:
    sys.exit(0)
f = s.makefile("rwb", buffering=0)
f.readline()
f.write((json.dumps({"execute": "qmp_capabilities"}) + "\n").encode()); f.readline()
f.write((json.dumps({"execute": "quit"}) + "\n").encode())
time.sleep(0.3)
s.close()
PY
for _ in $(seq 1 30); do kill -0 "$QPID" 2>/dev/null || break; sleep 0.2; done
kill "$QPID" 2>/dev/null || true
wait "$QPID" 2>/dev/null || true
if [ "$OK" != 1 ]; then
  echo "FAIL: snd-test did not report OK" >&2
  tr -d '\r' < "$SERIAL" | grep -aE "snd-test:|proc: /dev/snd|virtio-snd" | tail -20
  exit 1
fi
tr -d '\r' < "$SERIAL" | grep -aE "snd-test:|proc: /dev/snd|virtio-snd" | tail -12

python3 - "$WAV" <<'PY'
import math, pathlib, struct, sys, wave
p = pathlib.Path(sys.argv[1])
if not p.exists():
    print("FAIL: no WAV"); raise SystemExit(1)
d = p.read_bytes()
if len(d) >= 44 and d[:4] == b"RIFF" and (struct.unpack("<I", d[4:8])[0] == 0 or struct.unpack("<I", d[40:44])[0] == 0):
    d = bytearray(d)
    d[4:8] = struct.pack("<I", len(d) - 8)
    d[40:44] = struct.pack("<I", len(d) - 44)
    p.write_bytes(d)
w = wave.open(str(p), "rb")
ch = w.getnchannels(); sw = w.getsampwidth(); rate = w.getframerate(); n = w.getnframes()
raw = w.readframes(n); w.close()
if ch != 2 or sw != 2 or n == 0:
    print(f"FAIL: WAV {ch}ch {sw*8}bit {n} frames"); raise SystemExit(1)
samples = struct.unpack(f"<{len(raw)//2}h", raw[:len(raw)//2*2])[0::ch]
rms = math.sqrt(sum(x*x for x in samples) / len(samples))
peak = max(abs(x) for x in samples)
def crossings(lo, hi):
    a = samples[int(len(samples)*lo):int(len(samples)*hi)]
    c = sum(1 for i in range(1, len(a)) if (a[i-1] < 0) != (a[i] < 0))
    return c / 2 / (len(a) / rate)
f1 = crossings(0.10, 0.40); f2 = crossings(0.60, 0.90)
duration = n / rate
print(f"wav: rate={rate} Hz, {ch}ch s{sw*8}, duration={duration:.3f}s, rms={rms:.0f}, peak={peak}")
print(f"tone sections: f1={f1:.0f} Hz, f2={f2:.0f} Hz")
ok = duration >= 0.30 and rms > 500 and peak < 32767 and 300 <= f1 <= 600 and 550 <= f2 <= 800
print("PASS: /dev/snd playback recorded as 440/660 Hz" if ok else "FAIL: WAV checks")
raise SystemExit(0 if ok else 1)
PY
