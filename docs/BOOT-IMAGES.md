# Boot-Images: QEMU und UTM

![rkos](../assets/logo/rkos-logo-256.png)

> **Architektur:** Der Kernel bootet nur noch; Desktop und Apps werden
> Userland-Prozesse. Verbindliche Schichtung und Migrationsplan:
> [STRUCTURE.md](STRUCTURE.md). Das neue Systemformat ist
> [PACKAGE.md](PACKAGE.md) (`system.rkos`, RKPK).

Das Release-Image wird mit `scripts/make-release-image.sh` gebaut:

```bash
scripts/make-release-image.sh          # baut dist/rkos-esp.img + Hashes
scripts/make-release-image.sh --clean  # entfernt Release-Artefakte vorher
```

Enthalten in `dist/rkos-esp.img` (64 MiB FAT32, Label `RKOS`):

| Pfad | Inhalt |
|---|---|
| `\EFI\BOOT\BOOTAA64.EFI` | UEFI-Bootloader |
| `\EFI\BOOT\rkos-kernel.elf` | Kernel (`kernel-boot`, Desktop-Default) |
| `\EFI\BOOT\system.rkos` | **System-Paket (RKPK)** – von Bootloader unverändert geladen, Kernel mountet `/` |
| `\EFI\BOOT\README.TXT` | kurze Boot-Hinweise |

`dist/MANIFEST.txt` und `dist/rkos-esp.img.sha256` enthalten Version, Commit,
Größen und SHA256. Das Image ist reproduzierbar (feste FAT-Volume-ID,
normalisierte Zeitstempel).

## UTM (macOS, Apple Silicon)

Siehe die kurze Anleitung in [`dist/README-UTM.md`](../dist/README-UTM.md).
Kurzfassung: **Emulate (QEMU-Backend)**, ARM64, UEFI, 4096 MB, `rkos-esp.img` als
**VirtIO**-Laufwerk, **Serial/Terminal** aktivieren. Die serielle Konsole ist
die zuverlässige Ein-/Ausgabe; die Grafik läuft über `virtio-ramfb` und wird
vom DE als `/dev/fb0` benutzt.

> **Beschleunigung:** UTM und das QEMU-Fallback-Paket laufen **emuliert**
> (`-cpu cortex-a57`, `-accel tcg,thread=multi`, UTM `Hypervisor=false`,
> `ForceMulticore=true`, SMP 1) – nicht unter HVF. Der native HVF-Lauf ist
> eine separate Kommandozeile (`-cpu host -accel hvf`), siehe
> [X86_64.md](X86_64.md#macos-m1-nativ) und die Messwerte in
> [PERFORMANCE.md](PERFORMANCE.md).

**Eine Quelle der Wahrheit:** `scripts/vm-spec.sh` beschreibt Maschine, CPU,
Geräte, Datenträger und Serial. `scripts/make-utm-bundle.sh` erzeugt daraus
Test-/Fallback- und UTM-Konfiguration (`run-qemu-mac.sh` und
`rkos.utm/config.plist`); `scripts/check-vm-parity.sh` prüft beide Artefakte
gegen die Spec und schlägt bei Abweichung fehl.

## macOS-Pakete (UTM / QEMU)

Beide Pakete werden aus `scripts/vm-spec.sh` generiert: CPU `cortex-a57`,
Accel `tcg,thread=multi` (UTM: `Hypervisor=false`, `ForceMulticore=true`),
4096 MB, SMP 1, Display `ramfb` (UTM: `virtio-ramfb`), Eingabe
`virtio-keyboard-device`/`virtio-tablet-device`, Sound `virtio-sound-device`,
Serial als Terminal. Die ESP ist read-only, die Datenplatte read-write; UTM
bekommt beide als qcow2.

| Datei | Inhalt |
|---|---|
| `dist/rkos.utm.zip` | `rkos.utm/` mit `config.plist`, `rkos-esp.qcow2`, `rkos-data.qcow2`, `efi_vars.fd` |
| `dist/rkos-qemu-mac.zip` | `rkos-esp.img`, `rkos-data.img`, `run-qemu-mac.sh`, `README.txt` |
| `dist/UTM-MANIFEST.txt` | Größen/Hashes beider Pakete + Quell-ESP |

**UTM:** `rkos.utm.zip` entpacken und `rkos.utm` in UTM importieren/öffnen.
**Manuell:** Neue VM → Emulate (QEMU-Backend) → ARM64 → UEFI → 4096 MB → 1 CPU →
VirtIO-Disk `rkos-esp.img` (read-only) + Datenplatte → Display Virtio-RAMFB →
Serial Terminal → `-device virtio-keyboard-device -device
virtio-tablet-device` als Additional Arguments → starten.

**Steuerung von Linux aus:** `scripts/mac-ctl.sh` verbindet sich per SSH mit
dem Mac und spricht den QEMU-Monitor auf TCP 4444 an: `status`, `serial [N]`,
`shot [out.png]`, `key <name>`, `type <text>`, `cmd <text>`, `quit`,
`restart <esp.img>`. Der Monitor wird bei Bedarf als SSH-Tunnel aufgebaut.
Host und Key kommen aus `RKOS_MAC_HOST`/`RKOS_MAC_KEY` (sauberer Weg, keine
persönlichen Daten im Skript); die eingebauten Defaults sind nur Komfort.

### Host-Zugang und Schlüsselrotation

Der frühere Debug-Schlüssel `.ssh/dsh_debug` war git-getrackt und ist damit
**kompromittiert** (er steckt in der Git-History). `.ssh/` ist aus dem Index
entfernt und in `.gitignore`; `scripts/check-secrets.sh` (über
`githooks/pre-push`) blockiert neue Secrets.

Rotation (neuen Key nie committen):

1. Neues Paar lokal erzeugen:
   `ssh-keygen -t ed25519 -a 100 -f ~/.ssh/rkos-mac -C rkos-mac`.
2. Öffentlichen Teil auf dem Mac hinterlegen:
   `ssh-copy-id -i ~/.ssh/rkos-mac.pub <user>@<mac-host>`.
3. Auf dem Mac in `~/.ssh/authorized_keys` den alten Eintrag entfernen
   (Kommentar `dsh-debug`); vorher ein Backup der Datei anlegen.
4. Alten lokalen Key löschen: `rm .ssh/dsh_debug .ssh/dsh_debug.pub`
   (und `.ssh/askpass.sh`, falls nicht mehr gebraucht).
5. Neuen Pfad setzen: `export RKOS_MAC_KEY="$HOME/.ssh/rkos-mac"` (oder Key
   nach `.ssh/dsh_debug` kopieren, damit der Default passt).
6. Prüfen: `scripts/mac-ctl.sh status`.

Ein History-Rewrite ist optional, solange es kein Remote gibt; vor einer
Veröffentlichung muss der alte Key als verbrannt gelten. Rewrite nur nach
Absprache (z. B. `git filter-repo --path .ssh --invert-paths`).

**Sound:** Das QEMU-Paket startet `-audiodev coreaudio,id=snd0` plus
`-device virtio-sound-device,audiodev=snd0`; bei Stille erzeugt
`RKOS_AUDIO=wav ./run-qemu-mac.sh` eine WAV-Datei. In UTM wird
`virtio-sound-device` als Sound-Karte eingetragen; UTM legt das
Spice-Audiogerät `audio0` an, der Ton läuft über die Host-Lautstärke. Die
Browser-VM bleibt ohne Audio.

## QEMU auf macOS (Apple Silicon)

Voraussetzungen: `brew install qemu`. Die Firmware liegt normalerweise unter
`$(brew --prefix)/share/qemu/`.

```bash
BREW_QEMU="$(brew --prefix)/share/qemu"
FW_CODE="$BREW_QEMU/edk2-aarch64-code.fd"
FW_VARS="$BREW_QEMU/edk2-aarch64-vars.fd"
[ -f "$FW_CODE" ] || FW_CODE="$BREW_QEMU/QEMU_EFI.fd"
cp "$FW_VARS" /tmp/rkos-vars.fd

qemu-system-aarch64 \
  -M virt -cpu cortex-a57 -accel tcg,thread=multi -m 4096 -smp 1 \
  -drive if=pflash,format=raw,unit=0,file="$FW_CODE",readonly=on \
  -drive if=pflash,format=raw,unit=1,file=/tmp/rkos-vars.fd \
  -drive file=dist/rkos-esp.img,format=raw,if=virtio,readonly=on \
  -drive file=build/utm-qemu-mac/rkos-data.img,format=raw,if=virtio \
  -audiodev coreaudio,id=snd0 \
  -device ramfb \
  -device virtio-keyboard-device \
  -device virtio-tablet-device \
  -device virtio-sound-device,audiodev=snd0 \
  -serial mon:stdio
```

- Diese Zeile ist genau das, was `scripts/make-utm-bundle.sh` aus
  `scripts/vm-spec.sh` in `run-qemu-mac.sh` erzeugt (`build/utm-qemu-mac/rkos-data.img` ist
  die Datenplatte aus dem Bundle).
- `-serial mon:stdio`: serielle Konsole im Terminal; `Ctrl-A c` wechselt zum
  QEMU-Monitor, `Ctrl-A x` beendet QEMU.
- `-device ramfb` ist optional. Ohne ramfb nutzt der Kernel die serielle
  Konsole; das UEFI-Menü bleibt sichtbar.
- Wenn dein QEMU kein `edk2-aarch64-vars.fd` mitbringt, nutze UTM oder ein
  `qemu-efi-aarch64`-Paket; die VARS-Datei muss beschreibbar sein.

## QEMU auf Linux (x86_64-Host, TCG)

Das Repo bringt EDK2 unter `tools/firmware/` mit:

```bash
cp tools/firmware/AAVMF_VARS.fd /tmp/rkos-vars.fd

qemu-system-aarch64 \
  -M virt -cpu cortex-a57 -m 4096 -smp 1 \
  -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
  -drive if=pflash,format=raw,unit=1,file=/tmp/rkos-vars.fd \
  -drive file=dist/rkos-esp.img,format=raw,if=virtio \
  -device ramfb \
  -device virtio-keyboard-device \
  -device virtio-tablet-device \
  -serial mon:stdio
```

Mit dem Repo-Wrapper (identisch, aber lokale QEMU-Bibliotheken):

```bash
tools/qemu -M virt -cpu cortex-a57 -m 4096 -smp 1 \
  -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
  -drive if=pflash,format=raw,unit=1,file=/tmp/rkos-vars.fd \
  -drive file=dist/rkos-esp.img,format=raw,if=virtio \
  -device ramfb -device virtio-keyboard-device -device virtio-tablet-device \
  -serial mon:stdio
```

Falls die UEFI-Firmware das `if=virtio`-Laufwerk nicht sieht, ist die
MMIO-Variante der verifizierte Fallback:

```bash
tools/qemu -M virt -cpu cortex-a57 -m 4096 -smp 1 \
  -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
  -drive if=pflash,format=raw,unit=1,file=/tmp/rkos-vars.fd \
  -drive format=raw,file=dist/rkos-esp.img,if=none,id=esp,readonly=on \
  -device virtio-blk-device,drive=esp \
  -serial mon:stdio
```

## QEMU ohne UEFI (direkter Kernel-Schnelltest)

Der Kernel kann ohne Firmware direkt gestartet werden. Das ist der schnellste
Smoke-Test, aber ohne Bootloader/Bootmenü:

```bash
# macOS Apple Silicon
qemu-system-aarch64 -M virt -cpu host -accel hvf -m 4096 -smp 1 \
  -nographic -kernel crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel

# Linux x86_64
qemu-system-aarch64 -M virt -cpu cortex-a57 -m 4096 -smp 1 \
  -nographic -kernel crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel
```

Erwartet: `rkos kernel: boot OK`, danach `rkos:/>`. Der direkte Kernel hat
keine ESP und keine Apps; die eingebauten Fallbacks bleiben verfügbar.

## Verifikation

Der Release-Build wurde mit `tools/qemu` + EDK2 headless geprüft:

```bash
cp tools/firmware/AAVMF_VARS.fd /tmp/rkos-vars.fd
timeout 70 tools/qemu -M virt -cpu cortex-a57 -m 4096 -smp 1 \
  -display none -serial stdio \
  -drive if=pflash,format=raw,unit=0,file=tools/firmware/AAVMF_CODE.fd,readonly=on \
  -drive if=pflash,format=raw,unit=1,file=/tmp/rkos-vars.fd \
  -drive format=raw,file=dist/rkos-esp.img,if=none,id=esp,readonly=on \
  -device virtio-blk-device,drive=esp
```

Im Log erscheinen `rkos bootloader: Boot-Menue`, `rkos kernel: boot OK` und
`rkos:/>`. Siehe `dist/MANIFEST.txt` für die SHA256-Summe des Images.
