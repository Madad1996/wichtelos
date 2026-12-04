# Testen

Alle Tests laufen ohne root, ohne KVM. Ein aarch64-Boot dauert ohne KVM ca. 20–40 s.

## 1. Terminal-Crate (Host, schnell)

```bash
export PATH="$HOME/.cargo/bin:$PATH"
cd crates/terminal && cargo test        # Host-Unit- und Integrationstests
```

## 2. UEFI-Bootloader im Emulator (realer Bootpfad)

```bash
scripts/build-esp.sh crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi build/esp.img
printf 'version\n' > build/inp.txt
python3 scripts/qemu-test.py --expect "Rust OS fuer AArch64" --input-file build/inp.txt --timeout 140
```

`qemu-test.py` wartet auf den Gast-Prompt, speist dann die Eingabe ein und prüft die
Ausgabe. Das ist der zuverlässige Weg (das Bash-Skript `qemu-test.sh` ist nur ein Wrapper).

## 3. Bare-Metal-Kernel (schneller Bring-up-Pfad)

```bash
(cd crates/kernel/kernel-boot && cargo build --release)
scripts/qemu-kernel-test.sh --expect "MMU enabled" --timeout 20
printf 'help\n' > build/kern-inp.txt
scripts/qemu-kernel-test.sh --input-file build/kern-inp.txt --expect "0.2.0 (kernel)" --timeout 40
```

Selbsttests des Kernels (per Feature):
```bash
scripts/qemu-kernel-test.sh --features selftest-mmu --expect "MMU high-half alias readback OK"
scripts/qemu-kernel-test.sh --features selftest-exception --expect "EXCEPTION: SVC"
```

## 4. Grafischer Kernel-Test (ramfb)

> Der frühere `scripts/qemu-kernel-gfx-test.sh` prüfte die inzwischen entfernte
> `gfx_demo`. Aktuell prüft `scripts/bootsplash-test.sh` den Bootscreen.

## 4a. Bootscreen (ramfb + GOP-Fallback, keine künstlichen Haltezeiten)

```bash
scripts/bootsplash-test.sh                 # baut Default + splash-hold, 4 QEMU-Läufe
scripts/bootsplash-test.sh --no-build --timeout 90
```

**Wichtig:** Der Default-Kernel hat **keine** künstlichen Splash-Haltezeiten.
Der Test baut zusätzlich einen expliziten `--features splash-hold`-Kernel, nur
um die Stage-Screenshots reproduzierbar zu machen; `splash-hold` ist Default
**AUS** und wird von keinem normalen Boot aktiviert.

Ablauf:

- **Default-Lauf (Desktop):** `-device ramfb -device virtio-keyboard-device`.
  Wartet auf `desktop: compositor first frame`, macht den Desktop-Screenshot
  und liest `bootsplash: desktop at X ms` (ohne Holds, typ. ~85 ms).
- **Default-Lauf (HMP-Stop):** derselbe Kernel; sobald der Serienmarker
  `bootsplash: stage 2` erscheint (nach dem Flush), schickt der Monitor `stop`
  und `screendump` → `01-no-hold-splash.png`. Belegt den Splash **ohne**
  Haltezeiten; danach wird QEMU beendet.
- **splash-hold-Testlauf:** separater Test-Kernel (`--features splash-hold`);
  wartet auf `bootsplash: stage 2`/`stage 4`, macht Early-/Mid-Screenshots und
  liest `bootsplash: desktop at Y ms` (~1,7 s) als Vergleich.
- **UART-only:** ohne ramfb/GOP/Framebuffer. Der Kernel muss den Splash still
  überspringen (`bootsplash: no framebuffer`), `rkos> shell ready` erreichen und
  darf keine `EXCEPTION` produzieren.

Der Test vergleicht **X << Y** (Default ohne Holds vs. `splash-hold`), prüft
Logo/Grün in den Splash-Bildern, unterschiedliche Early/Mid-Stages und den
Desktop-Übergang.

Artefakte in `build/bootsplash/`:

| Datei | Inhalt |
|---|---|
| `01-no-hold-splash.png` | Default-Kernel, HMP-Stop nach Stage 2 (3/6, keine Holds) |
| `02-early-hold.png` | splash-hold-Testkernel, Stage 2 (3/6) |
| `03-mid-hold.png` | splash-hold-Testkernel, Stage 4 (5/6) |
| `04-desktop.png` | Default-Kernel, Desktop nach dem ersten Compositor-Frame |
| `serial-default.log`, `serial-no-hold.log`, `serial-hold.log`, `serial-uart.log` | Serienlogs inkl. `bootsplash: desktop at X/Y ms` |

Die Kernel-Uptime beim Desktop-Übergang steht im Serienlog; die Wanduhrzeit ab
QEMU-Start ist wegen des Emulator-/TCG-Starts höher. Der Default-Build hat keine
künstliche Verzögerung; `splash-hold` dient ausschließlich dem Screenshot-Test.

## 4a2. Display-Aufloesung (ramfb, Laufzeit)

```bash
scripts/display-test.sh
```

Prueft in einem QEMU-Lauf:
- Boot mit ramfb + virtio-keyboard, Desktop bei **1024x768**;
- HMP `sendkey f9` -> naechster kuratierter Modus **1280x720**,
  Serilog `display: ramfb 1280x720 (neu gesetzt)`, Screenshot 1280x720;
- ein zweiter Boot mit einer FAT-Datenplatte, auf der
  `/rkos/settings.conf` `display_width=1280`/`display_height=720` enthaelt:
  der Kernel wendet die Aufloesung beim Boot an (gleicher Log);
- ein GOP-Lauf (`gop-bartest`, ohne ramfb): `display: GOP 800x600 (fest)`,
  kein Schreibzugriff, keine `EXCEPTION`, Shell startet.

Artefakte: `build/display/01-boot-1024x768.png`, `02-f9-1280x720.png`,
`03-config-1280x720.png`, `serial-*.log`. Die Screenshots werden ueber den
PPM-Header auf ihre Pixelgroesse geprueft.

## 4b. Maus (virtio-tablet)

```bash
scripts/qemu-mouse-test.sh      # bewegt den Zeiger per RFB, prueft Cursor-Pixel,
                                # [F1] Hilfe und Startmenue-Klicks (Logo -> Eintrag)
scripts/flicker-test.sh         # Compositor/Dirty-Rects: 20 Mausbewegungen per RFB, Screenshots, fps/present_kb
```

## 4b2. Apps als ELF aus dem Initramfs (QEMU)

```bash
scripts/apps-fs-test.sh              # baut Kernel, Bootloader, App-ELFs, apps.rkos
                                     # prueft Serilog + Screenshots (Font-Matching):
                                     # terminal.elf, Sysinfo-/Dateien-Launcher,
                                     # VNC-Eingabe "version" -> 0.2.0 (kernel)
scripts/apps-fs-test.sh --no-apps    # ESP ohne apps.rkos -> einkompilierter Fallback
```

Der Test klickt das `rkos`-Logo und die Eintraege im Startmenue ueber RFB (`scripts/vnc-mouse.py`) und
prueft den Fensterinhalt pixelgenau mit `scripts/screenshot-text.py` (liest die
8x16-Font aus `crates/gfx/src/font.rs`, keine OCR-Abhaengigkeit). VNC-Port 5958.

## 4b3. Persistente Datenplatte `/disk` (QEMU)

```bash
scripts/disk-test.sh     # ESP + 32-MiB-FAT32-Datenplatte (build/disk.img),
                         # zwei Boots: `write /disk/hello.txt rkos` ->
                         # `ls /disk`/`cat` -> Host-Image mit mdir/mcopy
                         # pruefen -> Reboot -> `cat` liefert "rkos"
```

Die Datenplatte wird ueber den `/EFI`-Eintrag von der Boot-ESP unterschieden
(siehe `kernel/src/disk.rs`). Ohne Datenplatte bleibt der Boot normal
(`disk: keine Datenplatte, nur Initramfs/TmpFs`); ein read-only angehaengtes
Image wird verworfen (`disk: blk1 ... ist read-only, uebersprungen`).

## 4b4. BusyBox (`/disk/bin/busybox` im Release)

Stand: 2026-12-03. BusyBox 1.37.0 (Alpine, static-PIE) ist **nicht** mehr im
Release-RKPK-Paket: `scripts/populate-data-disk.sh` kopiert es nach
`/disk/bin/busybox`; die Shell durchsucht `/apps` und `/disk/bin`
(`ShellContext::search_paths`), also funktionieren `run busybox ls` und
`run /disk/bin/busybox ls`. Fehlt die Datenplatte, meldet `run busybox`
`busybox: nicht gefunden (/disk/bin/busybox)`.
Release-Paket: `scripts/build-apps.sh`; Testpaket: `scripts/linux-abi-test.sh`
(dieses legt seine eigene BusyBox-Kopie weiterhin unter `/apps/busybox` ab).

```bash
scripts/linux-abi-test.sh
# baut system.rkos mit /apps/busybox, /apps/hello, /system/start=syscall-hello
# und prueft EL0/SVC. Standardstart ist syscall-hello -> PARTIAL, solange die
# Start-Argv-Anbindung offen ist.
```

BusyBox als ersten Prozess startet der argv-Launcher
`tools/busybox/busybox-run.S` (execve von `/apps/busybox` mit argv[0]="sh",
`PATH=/apps`). Er wird unter `0x40_0000` gelinkt; `0x5000_0000` liegt im
TTBR0-Identity-Fenster und scheitert mit `NoExec`.

```bash
aarch64-linux-gnu-as -o build/bb-run.o tools/busybox/busybox-run.S
aarch64-linux-gnu-ld -T tools/busybox/busybox-run.ld -o build/bb-run build/bb-run.o
# RKPK-Paket: /system/start=build/bb-run, /apps/busybox, /etc/motd
EFI=crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi
KERNEL=crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel
mkdir -p build/bb-root/system build/bb-root/apps build/bb-root/etc build/bb
cp build/bb-run build/bb-root/system/start
cp tools/busybox/aarch64/busybox build/bb-root/apps/busybox
printf 'motd aus dem RKPK-Paket\n' > build/bb-root/etc/motd
chmod 0755 build/bb-root/system/start build/bb-root/apps/busybox
cargo run --quiet --manifest-path crates/pkg/Cargo.toml --bin rkos-pkg-build -- \
  --out build/bb/system.rkos build/bb-root
scripts/build-esp.sh "$EFI" build/bb/esp.img 64 "$KERNEL" build/bb/system.rkos
```

Erwartete Serilog-Zeilen (verifiziert):

```text
proc: exec /system/start (66576 bytes, entry=0x400000, ...)
BUSYBOX_ALIVE
BUSYBOX_APPLET
motd aus dem RKPK-Paket
proc: /system/start (pid 1) exit code 0
proc: test OK
```

Die direkte Start-Argv-Anbindung im Kernel (argv fuer `/system/start`) ist
offen; BusyBox liest das Applet aus argv[0]. Deshalb nutzt der BusyBox-Test
den Launcher, waehrend `scripts/linux-abi-test.sh` weiterhin den EL0/SVC-Pfad
mit `syscall-hello` prueft (PARTIAL).

## 4b5. Shell-Persistenz auf `/disk` (rw-Mount)

Die Shell schreibt ueber `MountFs` in die FAT32-Datenplatte. Die Browser-VM
haengt `build/disk.img` (`RKOS_VM_DISK`) automatisch als zweites virtio-blk
an; im laufenden Desktop Terminal-Fenster oeffnen (Startmenue oder F2)
und tippen:

```bash
python3 scripts/vnc-type.py 5901 "write /disk/persist.txt hallo"
python3 scripts/vnc-type.py 5901 "ls /disk"          # persist.txt
python3 scripts/vnc-type.py 5901 "cat /disk/persist.txt"

curl -X POST http://127.0.0.1:8787/api/vm/restart     # Neustart
# Terminal erneut oeffnen, dann:
python3 scripts/vnc-type.py 5901 "cat /disk/persist.txt"   # -> hallo
```

Erwartete Serilog-Zeile: `disk: /disk als Mount in der Shell (rw)`.
`scripts/disk-test.sh` prueft dieselbe Platte blockweise (mounten, schreiben,
Host-Image inspizieren); `crates/terminal/tests/mount_view.rs` deckt die
Shell-Ebene mit einem Mock-`MountFs` ab (`write`/`ls`/`cat`/`mkdir`/`rm`,
Prefix-Aufloesung, Shadowing).

## 4b6. Uhrzeit und Zeitzone (`date`, `uptime`, `tz`)

Host-Tests der Formatierung und der Kommandos (24h/12h, Mitternacht, negativer
Offset, no-RTC-Fall, `tz`-Parsing):

```bash
cd crates/terminal
cargo test --lib clock            # Formatierung/Parsing (src/clock.rs)
cargo test --test clock           # Shell-Ausgabe der drei Kommandos
```

Im laufenden Terminal (UEFI-Shell oder Desktop):

```bash
date                 # "Do 3. Dez 2026, 20:15:42 CET (UTC+01:00)"
uptime               # "up 5m 12s"
tz                   # "Zeitzone: CET (UTC+01:00), 24h"
tz +02:00            # nur diese Sitzung; danach zeigt date CEST (UTC+02:00)
tz -05:30            # negative Offsets ohne Label
```

Ohne RTC-Quelle (`now_epoch() == 0`, z. B. im UEFI-Bootloader ohne Firmware-Zeit)
druckt `date` `keine RTC, Uptime 00:05:12`. Der Kernel setzt `
ShellContext::now_epoch/uptime_ms` aus `clock::now_epoch()/clock::uptime_ms()`
und `utc_offset_minutes`/`tz_label`/`clock_24h` aus `rkos-config`.

## 4b7. Editor (`nano.elf`)

Host-Tests der Portierung (Dokument, Keymap, Screen-Grid, Datei-I/O,
Undo/Redo, Suche/Ersetzen):

```bash
cd crates/apps/nano && cargo test
cd crates/modloader && cargo test        # Fensterplan inkl. NANO_BASE
scripts/build-apps.sh                    # packt /bin/nano.elf in apps.rkos
```

QEMU-E2E (Desktop + Initramfs + 16-MiB-FAT32-Datenplatte):

```bash
# ESP mit Kernel und apps.rkos bauen, FAT32-Image anlegen
scripts/build-esp.sh crates/bootloader/target/aarch64-unknown-uefi/release/rkos-bootloader.efi \
    build/nano-esp.img 64 crates/kernel/kernel-boot/target/aarch64-unknown-none/release/rkos-kernel
dd if=/dev/zero of=build/nano-disk.img bs=1M count=16 status=none
mkfs.vfat -F 32 -n RKOSDATA build/nano-disk.img

# QEMU mit ramfb/VNC (privater Port, z. B. 5959) + zweiter virtio-blk-Platte
# starten, dann:
python3 scripts/vnc-mouse.py 5959 30 753 1 30 753 0     # Startmenue oeffnen
python3 scripts/vnc-mouse.py 5959 108 714 1 108 714 0   # Eintrag "Editor"
python3 scripts/vnc-type.py 5959 "hallo aus nano" --no-enter
# Esc-Menue -> "Speichern unter" -> Pfad tippen -> Enter
```

Erwartet: Statuszeile `Gespeichert: /disk/test.txt`, Host-Image enthaelt
`TEST.TXT` (`mdir -i build/nano-disk.img ::/`), nach Reboot liefert
`cat /disk/test.txt` im Terminal denselben Text. Screenshot: `build/nano.png`.

## 4b8. Kernel-Notbildschirm (sichtbarer Boot-Fehler)

```bash
scripts/emergency-screen-test.sh
```

Baut Kernel + Bootloader, packt ein RKPK-Paket mit einer **Textdatei** als
`/system/start`, bootet UEFI + ramfb und prueft:

- Serilog enthaelt `fallback: rkos: Desktop konnte nicht starten` und
  `/system/start: ENOEXEC (execve)`,
- der HMP-Screendump (`build/emergency-screen.png`) enthaelt helle Textpixel,
  den roten Titel und den dunklen Hintergrund,
- der Kernel haelt nach dem Notbildschirm an (`emergency::report`).

Der Notbildschirm zeichnet mit einem eigenen 8x16-Byte-Font direkt auf den
BootInfo-/ramfb-Framebuffer (`crates/kernel/kernel/src/emergency.rs`), ohne
VFS/`/dev/fb0`, ohne UI-Crate und ohne Allokation. UART und `rklog` bleiben die
Detaildiagnose. Der Bootloader zeichnet Handover-Fehler (`package missing`,
`kernel segment is outside ...`) gross auf den GOP-Framebuffer
(`crates/bootloader/src/emergency.rs`), die UEFI-Konsole bleibt aktiv.

## 4c. Desktop-Startmenü und Fenster (Host, schnell)

```bash
cd crates/de && cargo test                   # wm, theme, launcher, mouse, resize, apps - ohne QEMU
cd crates/de && cargo test --test launcher   # Startmenü: Logo-Klick, Pfeile/Enter, Hover, 320x200
cd crates/de && cargo test --test theme      # Ecken, Schatten, Fokuslinie, Gradient, Paletten
cd crates/de && cargo test --test clock      # Uhr-Puffer, Rendering, Sichtbarkeit, Kürzung
cd crates/de && cargo test --test resize     # Maus-Resize: Kanten/Ecke, Clamps, Minimum, Maximieren

# DE als Prozess + Surface-Protokoll (Host, ohne Kernel-IPC)
cd crates/de-bin && cargo test              # Prozess-Loop, Input-Decoder, Surface-Server
cd crates/surface && cargo test             # Wire-Format, Registry, Damage, Routing, Client
cd crates/de-bin && cargo build --release --target aarch64-unknown-none --features sys
scripts/build-de-elf.sh                     # baut build/de.elf
cd crates/de-bin && cargo run --example surface_demo   # build/surface-demo.png
```

## 5. Browser-Emulator (Live)

- Dashboard: <http://192.168.0.93:8787/> (Emulator eingebettet, Tastatur aktiv)
- Direkt: <http://192.168.0.93:8787/vm>
- Tastatur per RFB in die laufende VM tippen: `python3 scripts/vnc-type.py 5901 "help"`
- VM neu starten: `curl -X POST http://127.0.0.1:8787/api/vm/restart`
- VM-Status: `curl -s http://127.0.0.1:8787/api/vm`

## 6. Gesamt-Smoke-Test (`scripts/smoke.sh`)

### 6.0 Schichtregeln-Gate

`scripts/check-layering.sh` läuft als erster Pflicht-Check in `scripts/smoke.sh`
(Default und `--full`). Er prüft `crates/kernel/**` auf verbotene UI-/Theme-
Referenzen (`rkos_de::theme`, `rkos_theme`, `Palette`, `Rgb`,
`rkos_compositor`, `rkos_bootsplash`-Farbtabellen), auf nicht erlaubte
`rkos_de::`-Imports (nur `Desktop`, `App`, `Window`, `Rect`, `Key`) und auf
`0xRRGGBB`-Farb-Literale (Ausnahme: `gfx_demo.rs` bzw. markierte
`LAYERING-ALLOW`-Zeilen). Ausgabe: `LAYERING: OK` oder `Datei:Zeile: Grund`,
Exit 1 bei Verstoß.

Der Gesamt-Smoke-Test prüft in einem Lauf alle Crates und die wichtigsten
Bootpfade. Er braucht weder root noch KVM und schreibt pro Check ein eigenes Log
nach `build/smoke/`.

### 6.1 Schnell (Default, ca. 3–30 s)

```bash
export PATH="$HOME/.cargo/bin:$PATH"
scripts/smoke.sh
```

Enthalten:

- **Schichtregeln** (`scripts/check-layering.sh`, verbindlich): keine
  Theme-/Compositor-/Farb-Literale im Kernel (siehe
  `docs/ARCHITECTURE.md`, „Schichtregeln (verbindlich)“).
- **Host-Tests** (`cargo test`) für `rkos-terminal`, `rkos-gfx`, `rkos-de`,
  `rkos-compositor`, `rkos-linux-abi`, `rkos-syscalls`, `rkos-vfs`, `rkos-proc`,
  `rkos-usermode`, `rkos-modloader`, `rkos-initramfs`, `rkos-log`,
  `rkos-app-abi` und `rkos-common`.
  `rkos-linux-abi` und `rkos-usermode` werden wegen ihrer
  `aarch64-unknown-none`-Default-Config mit
  `--target x86_64-unknown-linux-gnu` getestet.
- **Release-Builds** von `rkos-arch`, `rkos-mm`, `rkos-drivers`, dem
  UEFI-Bootloader und dem Default-Kernel.
- **App-Pfad**: `scripts/build-apps.sh` baut `terminal.elf`, `sysinfo.elf`,
  `files.elf` und `build/apps/apps.rkos`; zusätzlich wird `crates/apps/rt`
  gebaut.

Es wird **kein QEMU** gestartet. Fehlt eine optionale Crate, wird der Punkt als
`SKIP` gemeldet (kein Fehler).

### 6.2 Vollständig (`--full`, mehrere Minuten)

```bash
scripts/smoke.sh --full
```

Zusätzlich zu allen Default-Checks:

| Check | Skript | Prüft |
|---|---|---|
| Kernel-Direktboot | `qemu-kernel-test.sh` | MMU/Heap/fbcon, Prompt `rkos:/>` |
| UEFI-Handover | `handover-test.sh` | EDK2 → Bootloader → Kernel, Prompt, `version`, Screenshot nicht schwarz |
| Framebuffer-Terminal | `qemu-fb-test.sh` | fbcon + VNC-Tastatur, Screenshot-Diff |
| Desktop + Maus | `qemu-mouse-test.sh` | DE mit Terminal-Fenster, virtio-tablet, Hilfe-Klick, Tastatur/Maus parallel |
| GOP-Framebuffer | `gop-test.sh --ramfb-fallback` | GOP-Pfad (EDK2-GOP), BGRX, Desktop ohne Tastatur, UART-`version`, Screenshot |
| Linux-ABI-Guard | `smoke.sh` (intern) | Feature aus: Default-Boot ohne Linux-ABI-Aktivität; Feature an **ohne** Initramfs: kein EL0-Start, Fallback zum Normalfrontend |
| Linux-ABI E2E | `linux-abi-test.sh` | RKPK-Systempaket + EL0 (`syscall-hello`); BusyBox via argv-Launcher (PARTIAL/SKIP-tolerant) |
| Default-Restore | `cargo build --release` | baut nach dem Feature-Build wieder den Default-Kernel |

Der Linux-ABI-Test baut die Feature-Variante in das normale Kernel-Target;
deshalb stellt der letzte Schritt den Default-Build wieder her. Der Guard baut
die Feature-Variante dagegen in ein privates Target unter
`build/smoke/linux-abi-feature-target`.

### 6.3 Ausgabe und Exitcode

```text
PASS  tests: rkos-terminal                               0s
FAIL  tests: rkos-de                                     0s  exit 101
SKIP  qemu: kernel/handover/fbcon/mouse                    use --full
...
== summary: 23 checks, 21 PASS, 0 FAIL, 2 SKIP in 3s ==
SMOKE: PASS
```

- **Exit 0**: kein `FAIL` (auch bei `SKIP`).
- **Exit 1**: mindestens ein `FAIL`; die fehlgeschlagenen Punkte werden am Ende
  noch einmal aufgelistet.
- `SKIP` bedeutet: optionale Crate/Feature noch nicht vorhanden oder `--full`
  nicht gesetzt – das ist kein Testfehler.
- Bei `FAIL` werden die letzten 8 Logzeilen und der Logpfad ausgegeben.
- `--verbose` (`-v`) zeigt zusätzlich die Logs erfolgreicher Checks.
- `--timeout N` setzt das Limit pro Check (Default 240 s; QEMU-Checks bekommen
  `2N`).

### 6.4 Voraussetzungen und Hinweise

- Toolchain wie in `docs/DEV.md`; `$HOME/.cargo/bin` muss im `PATH` liegen
  (macht das Skript selbst).
- Für `--full`: `tools/qemu` und EDK2 in `tools/firmware/`; für den
  Linux-ABI-Test die vorab geholten BusyBox-Artefakte
  (`scripts/fetch-busybox.sh`, einmalig mit Netz).
- Die VNC-Ports **5909/5709** (Maus) und **5955/5755** (fb) müssen frei sein;
  nicht parallel zu einer Live-VM starten, die diese Ports belegt. Sind sie
  belegt, wartet der Smoke kurz und meldet den betroffenen Check als `SKIP`
  (kein Fehler), damit parallele Agentenläufe den Gesamt-Smoke nicht rot färben.
- `linux-abi-test.sh` nutzt `build/linux-abi/` für Summary und Build-Logs;
  deshalb nicht zwei Läufe gleichzeitig starten. Der Smoke legt Serial-Log und
  ESP unter `build/smoke/` ab, um Kollisionen zu reduzieren.
- Ohne KVM sind die QEMU-Checks langsam; `--full` als Managed Background Job
  starten (z. B. `scripts/smoke.sh --full > build/smoke-run.log 2>&1 &`).
- Der Linux-ABI-Guard ist die Regression für die Anforderung „Feature
  `linux-abi` verändert den Default-Boot nicht“. Ein `FAIL` dort ist ein
  Integrationsbefund, kein Harness-Fehler.

## 7. Gesamttest `scripts/verify-all.sh`

`verify-all.sh` ist der automatisierte Gesamtcheck (Layering, alle Host-Unit-
Tests, Builds, QEMU-E2E mit Persistenz). Er ergänzt `smoke.sh`: der Smoke bleibt
der schnelle Entwicklercheck, `verify-all.sh` ist die Freigabe-/CI-Stufe.

```bash
scripts/verify-all.sh              # alles (ca. 6 min ohne KVM)
scripts/verify-all.sh --quick      # Layering + VM-Parität + Host-Tests (ca. 8 s)
scripts/verify-all.sh --no-qemu    # alles ausser QEMU
```

- **Exit 0** nur wenn kein `FAIL` (auch bei `SKIP`), sonst 1.
- Ein `flock` auf `build/.verify.lock` verhindert parallele Läufe: ein zweiter
  Lauf bricht sofort mit Exit 2 und einer klaren Meldung ab (kein stilles
  Warten). Das schützt `build/disk-verify.img`, die VNC-Ports und
  `build/verify/latest`.

### 7.1 Stufen

| Stufe | Was geprüft wird |
|---|---|
| `layering` | `scripts/check-layering.sh` → `LAYERING: OK` |
| `vm:parity` | `scripts/check-vm-parity.sh` prüft `config.plist`/`run-qemu-mac.sh` gegen `scripts/vm-spec.sh` (SKIP, solange keine Bundle-Artefakte existieren) |
| `host:<crate>` | `cargo test` je Crate mit Testzielen (aarch64-Crates mit `--target x86_64-unknown-linux-gnu`); Ergebnis je Crate |
| `build:kernel` | `crates/kernel/kernel-boot` Release-Build |
| `build:bootloader` | UEFI-Bootloader Release-Build |
| `build:de-elf` | `build/de.elf` über `scripts/build-de-elf.sh` |
| `build:apps` | App-ELFs + RKPK-Paket über `scripts/build-apps.sh` |
| `build:package` | `rkos-pkg-build --check` (RKPK-Struktur/CRC) |
| `limits` | Kernel-`.bss` < `0x44000000`, Paket < 16 MiB, `/system/start` == `build/de.elf`, `/apps/terminal.elf` vorhanden |
| `qemu:fixture` | 64-MiB-ESP, frische FAT32-Platte `build/disk-verify.img` (32 MiB, `/rkos` + Seed-Config), freier VNC-Port |
| `qemu:boot` | erster Frame, kein `de: panic`/`fallback:`/`no program` |
| `qemu:terminal-autostart` | `de: started /apps/terminal.elf`, Surface verbunden, `attach ok id=1001` |
| `qemu:terminal-ls` / `-motd` | `ls /`, `cat /etc/motd` per VNC, Screenshot-Textmatch |
| `qemu:settings-run` | `run settings` → `attach ok id=2001`, Fenster sichtbar |
| `qemu:settings-theme` | Theme-Wechsel (System 7) per `Right`/`Down`/`S`, Screenshot-Diff ≥ 2 % |
| `qemu:settings-save` | `/disk/rkos/settings.conf` im Host-Image |
| `qemu:settings-persist` | nach Kaltstart: `cat /disk/rkos/settings.conf` zeigt `theme=` |
| `qemu:disk-write` / `-root-write` | `write /disk/rkos/verify.txt hallo` bzw. `/disk/verify-root.txt`, Host-Image |
| `qemu:disk-persist*` | dieselben Dateien nach Kaltstart |
| `qemu:disk-mkdir` | `mkdir /disk/verify-newdir` legt ein Verzeichnis an |
| `qemu:gb` | `run /apps/gb.elf` → `attach ok id=3001`, ROM-Picker zeigt `tobu.gb` |
| `qemu:sysinfo` | `run /apps/sysinfo.elf` → `attach ok id=4001`, Fenster sichtbar |
| `qemu:sound` | `scripts/audio-test.sh`: virtio-snd → WAV, 440/660 Hz (SKIP ohne Gerät) |

Die Settings-ID `2001` ist fest (Terminal = Client 1). GB läuft vor Sysinfo
(Client 3 → 3001, Client 4 → 4001), damit die Terminal-Eingabe nach dem
animierten Sysinfo-Fenster nicht austrocknet. Der Test schließt Apps nach dem
Screenshot per `Ctrl+D`, setzt vor langen Kommandos eine Pause und prüft das
Echo der getippten Zeile; das kompensiert den kleinen QEMU-Input-Ring.

### 7.2 Report

Artefakte unter `build/verify/<timestamp>/`:

| Datei | Inhalt |
|---|---|
| `summary.txt` | `[PASS]/[FAIL]/[SKIP] <stage> - <detail>`, Zähler, Dauer; bei `FAIL` die letzten 20 Serial-Zeilen |
| `summary.json` | maschinenlesbar (Schema `rkos.verify.v1`) |
| `logs/` | ein Log je Stufe, `serial-boot1/2.log`, `qemu-boot1/2.log` |
| `*.png` | Screenshots: `01-boot`, `03-terminal-ls`, `04-terminal-motd`, `04b-disk-write`, `05-settings`, `06-settings-before/theme`, `07-settings-saved`, `07b-theme-restored`, `10-gb`, `09-sysinfo`, `11-reboot`, `12-settings-persist`, `13-disk-persist`, `14-disk-persist-root` |

`build/verify/latest` zeigt auf den letzten Lauf. Das JSON ist für das
Dashboard gedacht:

```json
{
  "schema": "rkos.verify.v1",
  "ok": true,
  "status": "PASS",
  "mode": "full",
  "duration_seconds": 365,
  "counts": {"total": 84, "pass": 66, "fail": 0, "skip": 18},
  "failed": [],
  "stages": [{"name": "qemu:boot", "status": "PASS", "detail": "...", "log": "logs/..."}],
  "badge": {"label": "rkos verify", "status": "PASS", "color": "green", "value": "66/84"},
  "artifacts": {"summary_txt": "...", "summary_json": "...", "screenshots": ["..."]},
  "latest": "build/verify/latest/summary.json"
}
```

Zusätzlich spiegelt jeder Lauf sein Ergebnis nach `.live/tests.json` unter
`verify.latest` sowie `verify.runs.quick` / `verify.runs.full`.

### 7.3 Pre-Push-Hook

```bash
scripts/install-hooks.sh            # .git/hooks/pre-push -> verify-all.sh --quick
scripts/install-hooks.sh --uninstall
RKOS_SKIP_VERIFY_HOOK=1 git push    # oder: git push --no-verify
```

Der Hook wird nur lokal installiert und nie eingecheckt. Ein vorhandener
fremder Hook wird vor dem Überschreiben gesichert.

### 7.4 Bekannte SKIPs

- Crates ohne Testziele (`crates/mm`, `common`, `arch`, `drivers`, Kernel-Crates)
  erscheinen als `SKIP ... keine Tests`; sie sind kein Fehler.
- Ein in der Taskliste genanntes, aber nicht vorhandenes Crate (`clock`)
  wird als `SKIP ... Crate fehlt` gemeldet.
- `qemu:sound` wird ohne `virtio-sound-device` oder ohne
  `scripts/audio-test.sh` übersprungen.
- `--no-qemu` meldet die QEMU-Stufe als `SKIP`; `--quick` lässt Builds und QEMU
  komplett aus.

## 8. Performance messen

Die FPS-Zahlen aus [PERFORMANCE.md](PERFORMANCE.md) werden im laufenden DE mit
dem **F9-Overlay** abgelesen: `FPS`, `avg ms (min/max)` über 120 Frames, eine
Sparkline der letzten 60 Frames, Heap, Prozesse, Surfaces, Dirty-Anteil,
Frame-Bytes und pro Surface-Client eine Zeile `#<client> <name> <fps>`.

- F9 wirkt global; ein Screenshot mit Overlay ist der Beleg
  (`build/agents/de-hud/overlay-*.png`).
- Die FPS-Zahl ist `1000 / mittlere Frame-Zeit` über ein 1-s-Fenster
  (`crates/de/src/overlay.rs`), keine Zählung der Frames im Fenster.
- Für den nativen Lauf auf Apple Silicon: `-cpu host -accel hvf -smp 1`, siehe
  [X86_64.md](X86_64.md#macos-m1-nativ). Emuliert (TCG) ist der Vergleichswert
  deutlich niedriger und nicht als Regression zu werten.

## 9. Fehler und offene Punkte

- **Hover über einem Surface-Fenster** (GameBoy, Terminal, Doom) machte die
  Client-Fläche bis 21:41 einfarbig. **Behoben:** `direct_eligible` entscheidet
  jetzt vor dem Zeichnen; Belege `build/hover-before.png` vs.
  `build/hover-after.png`; Details in [GRAPHICS.md](GRAPHICS.md#33-behobener-fehler-hover-über-surface-fenstern).
  Die QEMU-Stages prüfen weiterhin keine Hover-Szenarien.
- **Timer-/Scheduler-Deadlines** sind teilweise erledigt: `nanosleep` blockiert
  echt, One-Shot-Timer `min(10 ms, Deadline)`, `wake_expired` + `wfi`; offen
  und optional ist nur die ASID-TLB-Optimierung (2B). Siehe
  [PROCS.md](PROCS.md) und [CODE-AUDIT.md](CODE-AUDIT.md).
