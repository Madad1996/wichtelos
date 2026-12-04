#!/usr/bin/env bash
# /dev/input0 acceptance: PL031 realtime, keyboard press/release, pointer move,
# left button press/release and wheel in the 8-byte rkos_hid::wire format.
set -uo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
OUT=build/input-test
LOG="$OUT/serial.log"
QMP="$(pwd)/$OUT/qmp.sock"
KERNEL=crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel
EFI=crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi
mkdir -p "$OUT"
rustc --target aarch64-unknown-linux-musl -O -C panic=abort -C strip=symbols \
  -C linker=aarch64-linux-gnu-gcc -o crates/usermode/testdata/input-test \
  crates/usermode/testdata/input-test.rs || exit 1
(cd crates/kernel/kernel-boot && cargo build --release --features linux-abi) || exit 1
rm -rf "$OUT/root"; mkdir -p "$OUT/root/system"
cp crates/usermode/testdata/input-test "$OUT/root/system/start"
(cd crates/pkg && cargo build --release --quiet --bin rkos-pkg-build) || exit 1
crates/pkg/target/release/rkos-pkg-build --out "$OUT/system.rkos" "$OUT/root" || exit 1
scripts/build-esp.sh "$EFI" "$OUT/esp.img" 64 "$KERNEL" "$OUT/system.rkos" >/dev/null || exit 1
rm -f "$LOG" "$QMP"
timeout 50 tools/qemu -M virt -cpu cortex-a57 -smp 2 -m 4096 \
  -display none -serial "file:$LOG" -qmp "unix:$QMP,server,nowait" \
  -device ramfb -device virtio-keyboard-device -device virtio-tablet-device \
  -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
  -drive if=pflash,format=raw,unit=1,file=build/linux-abi/vars.fd \
  -drive format=raw,file="$OUT/esp.img",if=none,id=esp,readonly=on \
  -device virtio-blk-device,drive=esp < /dev/null >/dev/null 2>&1 &
QPID=$!
for _ in $(seq 1 30); do
  sleep 1
  grep -aqF "input-test: waiting" "$LOG" 2>/dev/null && break
done
python3 - "$QMP" <<'PY'
import json, socket, sys, time
path = sys.argv[1]
for _ in range(40):
    try:
        sock = socket.socket(socket.AF_UNIX); sock.connect(path); break
    except OSError: time.sleep(0.2)
else:
    print("qmp: not reachable"); sys.exit(0)
f = sock.makefile("rwb", buffering=0)
f.readline()
def cmd(obj):
    f.write((json.dumps(obj) + "\n").encode())
    try: f.readline()
    except Exception: pass
    time.sleep(0.2)
cmd({"execute": "qmp_capabilities"})
cmd({"execute": "input-send-event", "arguments": {"events": [
    {"type": "abs", "data": {"axis": "x", "value": 16000}},
    {"type": "abs", "data": {"axis": "y", "value": 12000}}]}})
cmd({"execute": "input-send-event", "arguments": {"events": [
    {"type": "btn", "data": {"down": True, "button": "left"}}]}})
cmd({"execute": "input-send-event", "arguments": {"events": [
    {"type": "btn", "data": {"down": False, "button": "left"}}]}})
cmd({"execute": "input-send-event", "arguments": {"events": [
    {"type": "rel", "data": {"axis": "wheel", "value": 1}}]}})
for down in (True, False):
    cmd({"execute": "input-send-event", "arguments": {"events": [
        {"type": "key", "data": {"down": down, "key": {"type": "qcode", "data": "a"}}}]}})
sock.close()
print("injected")
PY
for _ in $(seq 1 12); do
  sleep 1
  grep -aqF "input-test: OK" "$LOG" && break
  grep -aqF "input-test: incomplete" "$LOG" && break
done
kill "$QPID" 2>/dev/null || true
wait "$QPID" 2>/dev/null || true
grep -aE "input-test:|input: mouse|proc: /dev/input0" "$LOG" | tail -30
if grep -aqF "input-test: OK" "$LOG"; then
  echo "INPUT-TEST: PASS"
else
  echo "INPUT-TEST: FAIL"
  exit 1
fi
