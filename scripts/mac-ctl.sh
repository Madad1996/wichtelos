#!/usr/bin/env bash
# Steuere die rkos-VM auf dem Mac ueber den QEMU-Monitor (TCP 4444) per SSH.
#
#   scripts/mac-ctl.sh status            # laeuft QEMU? mit welchen Args?
#   scripts/mac-ctl.sh serial [N]        # letzte N Log-Zeilen (default 25)
#   scripts/mac-ctl.sh shot [out.png]    # Screendump holen (default build/mac-live.png)
#   scripts/mac-ctl.sh key <name>        # eine QEMU-Taste (ret, esc, up, down, spc, slash, ...)
#   scripts/mac-ctl.sh type <text>       # Text tippen (a-z 0-9 space / . - , =)
#   scripts/mac-ctl.sh cmd <text>        # Text tippen + Return
#   scripts/mac-ctl.sh quit              # VM beenden
#   scripts/mac-ctl.sh restart [--tcg] <esp.img> [data.img] # ESP (+ optionale FAT-Datenplatte) hochladen + VM mit cocoa-Fenster neu starten
#                                                --tcg: Cortex-A57/TCG statt HVF (Repro)
#
# Auf dem Mac: ~/rkos-mac/ mit fw-code.fd, fw-vars.fd, rkos-esp.img.
set -uo pipefail
cd "$(dirname "$0")/.."

# Only one agent may drive the Mac VM at a time: a second mac-ctl invocation
# must fail fast with a clear message instead of interleaving sendkey/screendump
# commands with the first one (this happened when two agents tested in parallel).
mkdir -p build
exec 7>build/.mac.lock
if ! flock -n 7; then
  holder="$(cat build/.mac.lock 2>/dev/null || true)"
  echo "mac-ctl: Mac ist belegt von ${holder:-unbekannt}" >&2
  exit 3
fi
printf '%s\n' "$$" >build/.mac.lock
HOST="${RKOS_MAC_HOST:-adrianwisst@192.168.0.249}"
KEY="${RKOS_MAC_KEY:-.ssh/dsh_debug}"
DIR='~/rkos-mac'
SSH=(ssh -F /dev/null -i "$KEY" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o ConnectTimeout=8)
SSHN=(ssh -N -F /dev/null -i "$KEY" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o ExitOnForwardFailure=yes)

# HVF is the default (native, ~3x faster). `--tcg` or RKOS_MAC_ACCEL=tcg keeps
# the emulated Cortex-A57 path for reproduction.
ACCEL_MODE="${RKOS_MAC_ACCEL:-hvf}"
# Audio backend; override with RKOS_MAC_AUDIODEV for the WAV fallback, e.g.
# RKOS_MAC_AUDIODEV="-audiodev wav,id=snd,path=/tmp/b18-mac.wav"
MAC_AUDIODEV="${RKOS_MAC_AUDIODEV:--audiodev coreaudio,id=snd}"
if [ "$ACCEL_MODE" = "tcg" ]; then
  VM_CPU="cortex-a57"; VM_ACCEL="tcg,thread=multi"; VM_SMP=2
else
  VM_CPU="host"; VM_ACCEL="hvf"; VM_SMP=1
fi

ensure_tunnel() {
  if ! ss -ltn 2>/dev/null | grep -q ':4444 '; then
    # Close the lock fd in the tunnel child: otherwise the long-lived ssh
    # process inherits build/.mac.lock and the lock is never released.
    "${SSHN[@]}" -L 4444:127.0.0.1:4444 "$HOST" >/dev/null 2>&1 7>&- &
    TUNNEL_PID=$!
    for _ in $(seq 1 25); do ss -ltn 2>/dev/null | grep -q ':4444 ' && return 0; sleep 0.2; done
    echo "mac-ctl: Monitor-Tunnel 4444 kam nicht hoch" >&2; return 1
  fi
}

mon() { # mon <hmp-command> [wait_s] [extra-commands...]
  ensure_tunnel || return 1
  python3 - "$@" <<'PY'
import socket,sys,time
cmds=sys.argv[1:]
wait=0.35
if cmds and cmds[-1].replace('.','',1).isdigit():
    wait=float(cmds[-1]); cmds=cmds[:-1]
s=socket.socket(); s.settimeout(10); s.connect(("127.0.0.1",4444)); time.sleep(0.4)
for c in cmds:
    s.sendall((c+"\n").encode()); time.sleep(wait)
    try: s.recv(65536)
    except Exception: pass
s.close()
PY
}

key_name() { case "$1" in
  ' ') echo spc;; '/') echo slash;; '.') echo dot;; '-') echo minus;; ',') echo comma;;
  '=') echo equal;; *) echo "$1";; esac; }

case "${1:-}" in
  status) line="$(timeout 20 "${SSH[@]}" "$HOST" 'pgrep -fl qemu-system-aarch64 | cut -c1-160' 2>/dev/null | grep qemu)"
        case "$line" in
          *"accel hvf"*) echo "hvftcg=hvf" ;;
          *"accel tcg"*) echo "hvftcg=tcg" ;;
          *) echo "hvftcg=unknown" ;;
        esac
        printf '%s\n' "$line" ;;
  serial) timeout 25 "${SSH[@]}" "$HOST" "tr -d '\r' < $DIR/serial.log" 2>/dev/null \
            | grep -aE '^(proc|de|vfs|gb|app|input|surface|virtio|module|display|settings|rkos|boot|pci|usb|fat|disk)' \
            | tail -n "${2:-25}" ;;
  shot) out="${2:-build/mac-live.png}"
        mon "screendump shot.ppm" 1.6 || exit 1
        # The SSH login banner precedes the PPM bytes; strip everything up to
        # the first P6 header so any framebuffer size works.
        timeout 40 "${SSH[@]}" "$HOST" "cat $DIR/shot.ppm" 2>/dev/null > "${out%.png}.raw"
        python3 -c 'import sys; raw=open(sys.argv[1],"rb").read(); i=raw.find(b"P6"); sys.exit(1) if i<0 else open(sys.argv[2],"wb").write(raw[i:])' "${out%.png}.raw" "${out%.png}.ppm"
        convert "${out%.png}.ppm" "$out" 2>/dev/null && echo "$out" ;;
  key) mon "sendkey $(key_name "$2")" 0.25 ;;
  move) mon "mouse_move ${2:?dx} ${3:?dy}" 0.25 ;;
  mdown) mon "mouse_button 1" 0.15 ;;
  mup) mon "mouse_button 0" 0.15 ;;
  type) t="$2"; args=(); for ((i=0;i<${#t};i++)); do args+=("sendkey $(key_name "${t:$i:1}")"); done
        mon "${args[@]}" 0.12 ;;
  cmd)  t="$2"; args=(); for ((i=0;i<${#t};i++)); do args+=("sendkey $(key_name "${t:$i:1}")"); done
        args+=("sendkey ret"); mon "${args[@]}" 0.12 ;;
  quit) mon quit 0.5; echo beendet ;;
  restart) shift
        if [ "${1:-}" = "--tcg" ]; then
          ACCEL_MODE=tcg; VM_CPU="cortex-a57"; VM_ACCEL="tcg,thread=multi"; VM_SMP=2; shift
        fi
        esp="${1:?esp.img}"
        data="${2:-}"
        # Stop the old VM *before* uploading: it keeps the data disk open
        # read/write and its write-back cache can overwrite freshly uploaded
        # sectors (corrupted FAT chains made large ROMs read short).
        timeout 30 "${SSH[@]}" "$HOST" "pkill -f qemu-system-aarch64; sleep 1; sync" >/dev/null 2>&1 || true
        timeout 90 "${SSH[@]}" "$HOST" "cat > $DIR/rkos-esp.img" < "$esp" || exit 1
        data_args=""
        if [ -n "$data" ]; then
          timeout 90 "${SSH[@]}" "$HOST" "cat > $DIR/rkos-data.img" < "$data" || exit 1
          # Second virtio-blk (id=data) after the ESP: the kernel mounts it as
          # /disk, so the ROMs live on the writable FAT data disk.
          data_args="-drive format=raw,file=rkos-data.img,if=none,id=data -device virtio-blk-device,drive=data"
        fi
        timeout 60 "${SSH[@]}" "$HOST" "pkill -f qemu-system-aarch64; sleep 1; cd $DIR; rm -f serial.log; nohup /opt/homebrew/bin/qemu-system-aarch64 -M virt -cpu $VM_CPU -accel $VM_ACCEL -m 4096 -smp $VM_SMP -drive if=pflash,format=raw,unit=0,file=fw-code.fd,readonly=on -drive if=pflash,format=raw,unit=1,file=fw-vars.fd -drive file=rkos-esp.img,format=raw,if=virtio $data_args -device ramfb -netdev user,id=net0 -device virtio-net-device,netdev=net0 -device virtio-keyboard-device -device virtio-tablet-device $MAC_AUDIODEV -device virtio-sound-device,audiodev=snd,streams=1 -display cocoa -monitor tcp:127.0.0.1:4444,server,nowait -serial file:serial.log >qemu-ctl.log 2>&1 </dev/null & sleep 15; echo SERIAL=\$(wc -c < serial.log)" 2>/dev/null | grep -E '^SERIAL=' ;;
  *) sed -n '2,18p' "$0" | sed 's/^# \{0,1\}//' ;;
esac
