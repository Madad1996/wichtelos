#!/usr/bin/env bash
set -uo pipefail
cd "$(dirname "$0")/.."
OUT=build/gb-pokemon-test; rm -rf "$OUT"; mkdir -p "$OUT"
cp tools/firmware/AAVMF_VARS.fd "$OUT/vars.fd"
MON="$PWD/$OUT/monitor.sock"; SERIAL="$OUT/serial.log"
tools/qemu -M virt -cpu cortex-a57 -smp 2 -m 4096 -display vnc=127.0.0.1:69 \
  -monitor "unix:$MON,server,nowait" -serial "file:$SERIAL" -device ramfb \
  -device virtio-keyboard-device -device virtio-tablet-device \
  -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
  -drive if=pflash,format=raw,unit=1,file="$OUT/vars.fd" \
  -drive format=raw,file=build/esp-terminal-process.img,if=none,id=esp,readonly=on \
  -device virtio-blk-device,drive=esp > "$OUT/qemu.log" 2>&1 &
QPID=$!; trap 'kill $QPID 2>/dev/null; wait $QPID 2>/dev/null' EXIT
for i in $(seq 1 150); do grep -aq "de: started /apps/gb.elf" "$SERIAL" && break; sleep 0.2; done
sleep 5
python3 - <<'PY'
import socket,struct,time
s=socket.create_connection(("127.0.0.1",5969),timeout=5); s.settimeout(5)
def rx(n):
 b=b""
 while len(b)<n: b+=s.recv(n-len(b))
 return b
rx(12); s.sendall(b"RFB 003.008\n"); n=rx(1)[0]; rx(n)
s.sendall(b"\x01"); rx(4); s.sendall(b"\x01"); rx(20); n=struct.unpack(">I",rx(4))[0]; rx(n)
def key(c):
 for d in (1,0): s.sendall(struct.pack(">BBHI",4,d,0,c)); time.sleep(.05)
 time.sleep(.15)
for c in (0xFF1B, 0xFF54, 0xFF0D):
 key(c)
time.sleep(4)
PY
python3 - "$MON" "$OUT/screen.ppm" <<'PY'
import socket,sys,time
s=socket.socket(socket.AF_UNIX,socket.SOCK_STREAM); s.settimeout(3); s.connect(sys.argv[1]); time.sleep(.2)
s.sendall(f"screendump {sys.argv[2]}\n".encode()); time.sleep(1); s.close()
PY
convert "$OUT/screen.ppm" build/gb-pokemon.png 2>/dev/null || true
tr -d '\r' < "$SERIAL" | grep -aE "roms|gb|GameBoy|attach ok|EXCEPTION" | tail -20
