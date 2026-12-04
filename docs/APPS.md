# rkos Desktop-Apps

Die Apps liegen als ELF im RKPK-Systempaket (`build/apps/system.rkos`) unter
`/apps/...`. `/system/start` ist PID 1 (`docs/PROCS.md`); der Desktop `de.elf`
(`crates/de-bin`) ist ein EL0-Prozess und Surface-Server. Er startet beim Boot
das Terminal – **weitere Programme werden ausschliesslich im Terminal
gestartet**: `run <name|pfad> [args...]` (Vorgabe: das DE-Menue startet keine
Apps mehr, keine Maus-Launcher). Der sequenzielle Runner parkt Kinder aktuell
noch (PROCS §1); sichtbare Prozessfenster folgen mit der Runner-Erweiterung.
`/apps/terminal.elf` ist als Prozess-Binary gebaut
(`crates/apps/terminal-shell`: Surface-Client-Fenster + VFS-Shell); der Start
haengt an der Runner-Limitierung aus PROCS §1. Auch die uebrigen
`/apps/*.elf` werden aus den `*-framework`-Crates als Prozess-ELFs gebaut;
die Legacy-App-ABI-Crates (`crates/apps/sysinfo` usw.) bleiben nur als
Kernel-Fallback. Fuer **neue** Programme ist das App-ABI geschlossen; sie sind
Prozesse (`docs/STRUCTURE.md`, `docs/PROCS.md`).

| App | Binary | Start | Quelle |
| --- | --- | --- | --- |
| Terminal | `/apps/terminal.elf` (Prozess) | wird beim Boot geoeffnet | `crates/apps/terminal-shell` + `crates/apps/terminal` |
| Sysinfo | `/apps/sysinfo.elf` | `run sysinfo` | `crates/apps/sysinfo-framework` |
| Dateien | `/apps/files.elf` | `run files` | `crates/apps/files-framework` |
| GameBoy | `/apps/gb.elf` | `run gb` | `crates/apps/gb-framework` + `crates/gb` |
| Einstellungen | `/apps/settings.elf` | `run settings` | `crates/apps/settings-framework` |
| Editor | `/apps/nano.elf` | `run nano` | `crates/apps/nano-framework` (Port von NanoRust) |

Legacy-App-ABI-Kopien (`crates/apps/sysinfo`, `…/files`, `…/gb`, `…/settings`,
`…/nano`) bleiben nur als Kernel-Fallback; gestartet werden die
Framework-Prozess-ELFs aus `/apps`.

## Prozessmigration (`docs/STRUCTURE.md`)

**Stand dieses Baums:** `/system/start` ist PID 1 (derzeit noch ein
Syscall-Smoke-Binary, bis der Terminal-Start im Paket steht); `de.elf`
(`crates/de-bin`) ist als Desktop-Prozess implementiert und host-getestet.
`/apps/terminal.elf` und die `*-framework`-Apps werden als Prozess-ELFs
gebaut. Der Kernel-Modloader (`appfs`/`modloader`) bleibt nur als Rueckfall
fuer die alten App-ABI-Crates/alte Initramfs-Images und faellt mit Phase E.

| Legacy (App-ABI v2) | Prozess (Ziel) |
| --- | --- |
| `rkos-app-abi`-VTable (`title/draw/key/set_data`) | Prozess-ABI + Syscalls; Fenster-/Event-Protokoll mit `de.elf` |
| Kernel-Framebuffer-Zeiger in `draw` | `/dev/fb0` per `mmap`, Fensterrechteck vom DE |
| `Key`-Events ueber die VTable | `/dev/input0` bzw. `KEY`-Events des Surface-Protokolls |
| Mount-Payload (`RKOSMNT1`, `MountFs`-Tabelle) | `open/read/write/getdents64` ueber die VFS-Fassade |
| Kernel pollt Config, `apply_display_mode` | DE-Prozess liest `settings.conf` und wendet Anzeige/Theme an |
| Apps per Modloader im Kernel-Adressraum | `/apps/*.elf` im RKPK-Paket, Start per `clone`+`execve` |

Die `*-framework`-Apps nutzen bereits die VFS-Fassade und ein
Surface-Fenster vom DE; nur die Legacy-App-ABI-Crates verwenden noch den
MountFs-Payload und `App::draw` als Kernel-Fallback. Die Anzeige-Zeile
aendert nur `display_width`/`display_height`; das Anwenden macht der
DE-Prozess.

## Surface-Client (Mini-Compositor)

`crates/surface-client` (`rkos-surface-client`) implementiert die Client-Seite
von `docs/SURFACE.md`: `no_std` + `alloc`, keine Kernel-Abhaengigkeiten, aber
ein optionaler Linux-ABI-`UnixTransport` fuer `/run/de.sock`.

```rust
use rkos_surface_client::{Client, SurfaceBuffer};
use rkos_surface_client::unix::UnixTransport;

let transport = UnixTransport::connect("/run/de.sock")?;
let mut client = Client::connect(transport, "terminal")?; // HELLO/WELCOME
client.create(720, 420)?;                                  // 2 Shm-Puffer
if let Ok(mut buffer) = client.buffer() {
    if let Some(mut fb) = buffer.framebuffer() {          // XRGB8888-View
        app.draw(&mut fb, rect, &palette);                // App zeichnet in Shm
    }
}
client.damage(0, 0, 720, 420);
client.commit()?;                                          // ATTACH+DAMAGE+COMMIT
while let Some(event) = client.poll_event()? {
    // CONFIGURE/FOCUS/KEY/POINTER/CLOSE/FRAME_DONE
}
```

Enthalten: Nachrichten-Encoder/Decoder, `SurfaceBuffer`-View mit Bounds/Damage,
Doppelpufferung, `CONFIGURE`-Resize, `FRAME_DONE`-Backpressure,
`REQUEST_CONFIGURE`/`SET_TITLE`/`DESTROY`. Der `UnixTransport` nutzt
`socket(AF_UNIX, SOCK_SEQPACKET)`, `memfd_create`, `mmap` und `SCM_RIGHTS`; der
Host-Test nutzt einen Mock-Server.

**Status:** Der Server laeuft in `de.elf` (`crates/de-bin`). `terminal.elf`
sowie die `*-framework`-Apps (`settings`, `sysinfo`, `files`, `gb`, `nano`)
laufen als Prozesse und nutzen den Client (Fenster, `KEY`-Events,
Damage/Commit). Die Legacy-App-ABI-Crates bleiben nur der Kernel-Fallback.

## Terminal als Prozess

`crates/apps/terminal-shell` baut `/apps/terminal.elf` als EL0-Prozess:

- **Fenster**: `Client<UnixTransport>` verbindet zu `/run/de.sock`, erzeugt
  eine 720x420-Surface, zeichnet `TerminalApp::draw` in einen
  `SurfaceBuffer`-Framebuffer und committet nur bei Tasten/Configure/Fokus.
- **Eingabe**: `Event::Key` → `key_from_code` (Surface-Protokoll:
  `0x8000 | ASCII-Zeichen` fuer Text, Linux-Codes fuer Sondertasten,
  `0x8003/0x800c/0x800d` fuer Ctrl+C/L/D) → `TerminalApp::key`.
- **Dateien**: `ShellContext::new_process(&ProcessVfs)`; `ProcessVfs`
  (`crates/apps/terminal-shell`) implementiert `rkos_terminal::Vfs` ueber
  `stat`/`open`/`read`/`write`/`getdents64`. Die Shell-Kommandos bleiben
  unveraendert, `/apps`-Tool-Erkennung inklusive.
- `exec` (fork/execve) und `reboot` (`reboot(2)`, `LINUX_REBOOT_CMD_RESTART`)
  sind gesetzt; `reboot` wurde in QEMU verifiziert (zwei
  `rkos bootloader: Boot-Menue`-Marker im Serilog, `proc: reboot requested by
  pid 2`). `now_epoch`/`uptime_ms`/`kmsg` folgen noch.

`crates/terminal` liefert dafuer: Shell/Grid/Kommandos, die `ShellFs`/`Vfs`-
Fassade und optional `surface::SurfaceIo` (Feature `surface`) fuer Programme,
die den `TextIo`/`LineEditor`-Pfad nutzen wollen. Der aktuelle Terminal-Prozess
zeichnet ueber `TerminalApp` (eigenes Grid); `SurfaceIo` ist host-getestet und
fuer die naechste Ausbaustufe (LineEditor + Tab-Completion im Prozess) bereit.

## App-Framework (`rkos-app`)

Neue Apps bauen nicht mehr ihr eigenes `_start`/Allocator/Syscall-Glue, sondern
nutzen [`docs/APP-FRAMEWORK.md`](APP-FRAMEWORK.md) und
`scripts/new-app.sh <name>`. Das Terminal bleibt Sonderfall (eigene Shell/Grid-
Anbindung); Settings/Sysinfo/Dateien sollen als naechste darauf portiert
werden.

## Automatische Tools (`/apps` + `/disk/bin`)

Jedes ELF-Programm in **`/apps`** oder **`/disk/bin`** ist ohne weitere
Registrierung ein Shell-Kommando: Datei ablegen (z. B. `/apps/gb.elf`,
`/disk/bin/busybox`) und schon funktionieren `gb`, `busybox`, `which busybox`,
`type busybox` und die Tab-Vervollstaendigung. Ein Neustart ist nicht noetig,
`apps`/`tools` scannen live. **Start ausschliesslich im Terminal**
(`run busybox …`, `run gb`), nicht ueber das DE-Menue.

Das Systempaket enthaelt nur noch die System-Apps; BusyBox liegt auf der
Datenplatte (`/disk/bin/busybox`, siehe `scripts/populate-data-disk.sh`), die
Testbinaries `hello`, `std-hello.elf` und `syscall-hello` sind nicht mehr im
Paket.

```text
/apps/gb.elf       ->  Kommando "gb"        (ELF-Magic, nicht der Dateiname)
/disk/bin/busybox  ->  Kommando "busybox"
/system/foo.elf    ->  KEIN PATH; nur "run /system/foo.elf"
/disk/apps/x.elf   ->  KEIN PATH; nur "run /disk/apps/x.elf"
```

Regeln:

- **PATH = `/apps` und `/disk/bin`** (`ShellContext::search_paths`, Default
  `["/apps", "/disk/bin"]`); `/apps` gewinnt bei Namensgleichheit.
- Eingebaute Kommandos (`cd`, `ls`, `cat`, `write`, `date`, ...) haben
  Vorrang; `type ls` zeigt den Konflikt, `run /apps/ls` erzwingt das Programm.
- Nicht-ELF-Dateien und Verzeichnisse werden ignoriert.
- `run /pfad/elf [args]` startet beliebige ELF-Pfade ausserhalb des PATH.
- Fehlt ein bare name, nennt `run` die durchsuchten Pfade, z. B.
  `run: busybox: nicht gefunden (/disk/bin/busybox) - Datenplatte fehlt …`.
- Die Shell-Discovery ignoriert `.meta` und leitet den Kommandonamen aus dem
  Dateinamen ab; `.meta`/`launcher.conf` sind fuer den App-Start nicht mehr
  relevant (DE-Menue startet keine Apps).

Damit ist ein neues Tool genau eine Datei: **Prozess-ELF nach `/apps` (oder
`/disk/bin`) legen, fertig** – es ist sofort Shell-Kommando und per
`run <name>` startbar. Systemprogramme bleiben in `/system`,
Nutzerdaten/Downloads unter `/disk/apps` und werden explizit mit `run /pfad`
gestartet.

### BusyBox (`/disk/bin/busybox`)

BusyBox **1.37.0-r32** (Alpine, static-PIE, ~1,1 MiB) ist **nicht** mehr im
RKPK-Systempaket. `scripts/populate-data-disk.sh` kopiert
`tools/busybox/aarch64/busybox` nach `/disk/bin/busybox`; ueber den PATH ist es
automatisch ein Shell-Kommando (`run busybox …`, `run /disk/bin/busybox …`).
Das Testpaket von `scripts/linux-abi-test.sh` legt sich seine eigene Kopie
weiterhin unter `/apps/busybox` ab (unabhaengig vom Release-Paket).

**QEMU/RKPK verifiziert (2026-12-03):** Mit dem Launcher
`tools/busybox/busybox-run.S` als `/system/start` (execve von
`/apps/busybox` mit argv[0]="sh"):

```text
BUSYBOX_ALIVE                  sh-Builtin
BUSYBOX_APPLET                 /apps/busybox echo, Applet-Dispatch
motd aus dem RKPK-Paket        /apps/busybox cat /etc/motd (RKPK-VFS)
proc: /system/start (pid 1) exit code 0
proc: test OK
```

Damit sind `fork`/`execve`/`wait4`, BusyBox-Applets und der Dateizugriff auf
das RKPK-Paket belegt.

**Start-Argv-Grenze:** Der Kernel startet `/system/start` mit
argv[0]="/system/start"; BusyBox waehlt sein Applet ueber argv[0]. Ein direktes
BusyBox als `/system/start` endet deshalb mit Exit 127 (Usage). Der Launcher
setzt argv[0]="sh" und `PATH=/apps` und muss unter `0x40_0000` gelinkt werden —
`0x5000_0000` liegt im TTBR0-Identity-Fenster und wird als `NoExec` abgelehnt.
Die direkte argv-Anbindung fuer den ersten Prozess ist im Kernel noch offen;
`scripts/linux-abi-test.sh` startet deshalb standardmaessig `syscall-hello`
(Ergebnis PARTIAL) und prueft nur die Praesenz von `/apps/busybox` im
Testpaket.

## Logs: `rklog`, `logs`, `dmesg`

Journalctl-Ersatz fuer den Kernel-Ring (`crates/terminal/src/log.rs`, Vertrag
in [`LOGGING.md`](LOGGING.md)). Liest `/dev/kmsg` ueber
`ShellContext::kmsg` (read/poll/ioctl), nie Kernel-Interna:

```text
rklog                       Ring als Klartext (eine Zeile pro Record)
rklog -n 50                 letzte 50
rklog -f                    follow via poll
rklog --since 12:00         ab 12:00 Ortszeit
rklog --boot                nur aktueller Boot
rklog -l warn -s proc       Level/Subsystem filtern
rklog -g exec               Substring (case-insensitive)
rklog --json                maschinenlesbare Zeilen
rklog -c                    Ring leeren (falls erlaubt)
rklog --save /disk/log/boot.log   anhaengen, 1-MiB-Rotation nach .1
```

Ausgabe: `2026-12-03 17:20:01.123 info  proc   exec /system/start (pid 1)`.
Ohne Kernel-Provider meldet das Kommando `rklog: /dev/kmsg nicht verfuegbar`.
Die Shell-Kommandoliste umfasst damit neben den Builtins (`cd`, `ls`, `cat`,
`write`, `mkdir`, `rm`, `date`, `uptime`, `tools`, `which`, `type`, `run`,
`tz`, …) auch die drei Log-Aliase.

## Einstellungen

`crates/apps/settings` ist eine reine Framebuffer-App (Tastatur; das App-ABI
hat noch keine Pointer-Events). Sie schreibt und liest die persistente
Konfiguration ueber den `MountFs`-Zugang, den auch das Terminal nutzt
(`/disk`, ABI-v2-Mount-Payload). Es gibt keinen eigenen FAT-Code in der App.

### Datei

`/disk/rkos/settings.conf`, flaches `key=value`-Format aus **`rkos-config`**
(Parser, Validierung und `to_text` werden direkt aus dem Crate verwendet; die
App hat keinen eigenen Serializer). Beispiel:

```text
# rkos settings -- one key=value per line, # starts a comment
accent=#7c6cf5
clock_24h=true
display_height=720
display_width=1280
show_seconds=false
theme=orchis-dark
timezone_label=CET
volume=70
utc_offset_minutes=60
# preserved unknown keys
show_date=0
```

- `theme`: `orchis-dark`, `classic`, `orchis-light` (`ThemeName::ALL`,
  `.label()` fuer die Anzeige, `.as_str()` fuer die Datei).
- `accent`: `#rrggbb`; die App bietet Indigo/Blau/Teal/Gruen/Orange/Rot an.
- `display_width`/`display_height`: Presets 800x600, 1024x768, 1280x720,
  1280x800, 1920x1080; krumme/ungerade Werte werden auf das naechste Preset
  geklemmt. `rkos-config` validiert gerade Werte in 320..=3840 bzw. 200..=2160.
- `utc_offset_minutes`: -720..840, Presets UTC/CET/CEST/EST/PST/JST/AEST.
- `clock_24h`, `show_seconds` werden von `rkos-config` als `true`/`false`
  geschrieben; `volume` ist die Master-Lautstaerke in Prozent (`0..=100`,
  Default 70). Der DE setzt sie auf den Mixer (`/dev/snd` folgt).
- `show_date` ist **app-lokal**: `rkos-config` hat noch kein Datumsfeld, daher
  liegt der Key in `Settings::extra`; der Kernel ignoriert ihn, bis Hermes das
  Feld ergaenzt. Die Zeile ist mit `*` markiert.
- Unbekannte Keys bleiben erhalten; fehlende Werte nutzen die Defaults von
  `rkos-config` (Orchis Dark, 1024x768, UTC-Label mit +60 min, 24h).

Im **Kernel-Fallback** liest der Kernel die Datei beim Boot und pollt sie; im
Prozess-Desktop liest/schreibt sie die Settings-App ueber VFS, und der
DE-Prozess wendet Theme/Zeitzone/Uhrzeit/Anzeige/Lautstaerke an.

### Bedienung

| Taste | Wirkung |
| --- | --- |
| Pfeil hoch/runter | Zeile waehlen |
| Pfeil links/rechts oder Enter | Wert aendern (Theme, Akzent, 24h/12h, Sekunden, Zeitzone, Datum, Anzeige, Lautstaerke) |
| `+` / `-` | Zeitzone in 15-Minuten-Schritten verschieben |
| `S` oder Enter auf „Speichern" | nach `/disk/rkos/settings.conf` schreiben |
| `Esc` | an den Window-Manager (App gibt es weiter) |

Die Zeile **Anzeige** zyklt durch die fuenf Presets; die Zeile
**Lautstaerke** in 5-%-Schritten (auch `+`/`-`). Die Fusszeile sagt
„Aufloesung wirkt sofort (ramfb); GOP ist fest." Die Aufloesung setzt im
Zielbild der DE-Prozess, die Lautstaerke der DE-Mixer.

Statuszeile: `Gespeichert auf /disk (...)`, `Konfiguration geladen von /disk`,
`Defaults aktiv (keine Config)` oder `Fehler: ...` (z. B. kein `/disk`).

### Testen

```sh
(cd crates/apps/settings && cargo test)
scripts/settings-test.sh           # QEMU: speichern -> Reboot -> Werte wieder da
```

Der QEMU-Test legt ein 32-MiB-FAT32-Image an, oeffnet die App ueber
`run settings`, aendert Theme/Akzent/Uhrzeit/Sekunden/Zeitzone/Datum
und die Anzeige-Zeile, speichert, prueft die Datei auf dem Host und bootet mit
demselben Image erneut.
Screenshots: `build/settings.png`, `build/settings-reboot.png`.

## Game Boy (DMG)

`crates/gb` (`rkos-gb`) ist ein dependency-freier `no_std` + `alloc`-Port von
**mizu-core 1.3.0** (MIT). Der komplette DMG-Pfad ist aktiv: SM83 inkl.
CB-Prefix und Interrupts, 64 KiB Bus, Timer/DIV, PPU (160x144, 4 Shades,
Scanline/STAT/LYC/VBlank), Joypad, OAM/Sprites, MBC1/2/3/5 und ROM-only.
CGB ist nicht Teil dieser Phase. Die **APU ist vollstaendig emuliert**:
Frame-Sequencer (512 Hz), NR10-NR52, Kanal 1/2 (Duty, Envelope, Sweep),
Kanal 3 (Wave-RAM, Bank 0/1), Kanal 4 (15/7-Bit-LFSR), NR50-Lautstaerke und
NR51-Panning. Die Ausgabe entsteht als 48-kHz-Stereo-`i16` im Kern
(`GameBoy::take_pcm`, fester 8-KiB-Ring). Der Framework-Prozess schiebt sie
ueber einen lockfreien SPSC-Ring zu einem eigenen Audio-Thread, der
1024-Frame-Perioden an `/dev/snd` schreibt; der Emulator-Frame macht keinen
Audio-Syscall. `gb_audio_dump=/disk/gb.wav` in
`settings.conf` schreibt die ersten 5 s als WAV auf die Datenplatte.

### ROM-Ablage und Start

- ROMs sind **nicht** Teil des RKPK-Systempakets. Sie liegen auf der
  beschreibbaren FAT32-Datenplatte (`/disk`, zweites virtio-blk) unter
  `/disk/roms`; `scripts/populate-data-disk.sh <disk.img>` legt dort alle
  `roms/*.gb`, `crates/gb/testdata/tobu.gb` und das Doom-WAD ab.
- Der GameBoy-Picker (`crates/apps/gb-framework`) startet in `/disk/roms`
  und faellt auf `/roms` zurueck (aeltere Images/Initramfs). Ein gespeichertes
  `gb_dir` gilt nur, solange das Verzeichnis noch eine ROM enthaelt.
- ROM-Endungen werden case-insensitiv erkannt (`.gb`/`.gbc`): reine
  8.3-Eintraege kommen als `TOBU.GB` vom FAT-Treiber und bleiben sichtbar.
- Ohne ROM zeigt der Picker "keine ROMs in /disk/roms oder /roms"; die App
  panicked nicht. ROMs groesser als 4 MiB werden mit einem Hinweis abgelehnt.
- Neue ROM: Datei nach `roms/` legen und `scripts/populate-data-disk.sh
  build/disk.img` ausfuehren (oder direkt per `mcopy` auf die Datenplatte).

### Tasten

| Taste | Game Boy |
| --- | --- |
| Pfeiltasten | D-Pad |
| `Z` | A |
| `X` | B |
| `Enter` | Start |
| `Backspace` | Select |
| `Escape` | Pause / Weiter |

Das App-ABI liefert nur Tastendruecke (keine Releases); die App haelt eine
Taste deshalb 6 Frames und laesst sie dann los.

### Rendering und Pacing

- Der Core liefert RGB888 (160x144x3). Die App skaliert mit Nearest-Neighbour
  (3x = 480x432, bei kleinen Fenstern automatisch 1x/2x) und zeichnet
  lauflangenweise, damit pro Frame nur wenige `fill_rect`-Aufrufe noetig sind.
- `wants_animation()` im App-Trait haelt den Kernel-Loop dirty; der
  Compositor praesentiert hoechstens alle 16 ms (ca. 60 Hz) und kopiert nur
  geaenderte Zeilen. Im QEMU-Test werden fps >= 20 gefordert; gemessen wurden
  mit QEMU/TGC auf dem Host **34-36 fps** (1024x768, 3x-Skalierung).
- Der Core hat ein Instruktionsbudget pro Frame (200_000 Steps), damit ein
  defektes ROM den Desktop nie blockiert. WRAM/VRAM liegen im Heap (Box), die
  APU sammelt in Phase 1 keine Samples.
- Kopfzeile: Titel + Mapper; rechts `PAUSE` bzw. `60 Hz`. Fusszeile:
  Tastenbelegung + Frame-Zaehler.

### Testen

```sh
# Core + App Host-Tests
(cd crates/gb && cargo test)
(cd crates/apps/gb && cargo test)

# QEMU-E2E: DE booten, Terminal starten, `run gb`, ROM/Frames/fps pruefen
scripts/gb-test.sh          # historischer Launcher-Test; neuer Start: `run gb` im Terminal
scripts/gb-test.sh --f6     # F6-Shortcut (gleicher Kernel-Pfad)
```

Der Test fordert `gb: frame 5` innerhalb von 10 s und vergleicht zwei
Screenshots im Abstand von 0.8 s.

Artefakte von `scripts/gb-test.sh`: `build/gb-test/serial.log`,
`build/gb-test/screen-gb1.png`, `build/gb-test/screen-gb2.png`.

## Editor (`nano.elf`)

**Status:** Prozess-Build via `crates/apps/nano-framework`; Start im Terminal
mit `run nano`. Der App-ABI-Kern (`crates/apps/nano`) dient als Fallback.
Der portierbare Kern (`doc.rs`, `screen.rs`, `keymap.rs`, `fileio`-Interface)
ist davon unabhaengig.

Ein nano-artiger Texteditor als eigenes App-ELF unter `/apps/nano.elf`
(Start: `run nano`). Der Editor ist ein Port von **NanoRust**
(MIT); Umfang der Wiederverwendung und Aenderungen stehen in
`crates/apps/nano/THIRD_PARTY.md`, der Upstream-Quelltext liegt als Referenz
unter `third_party/nanorust`.

### Funktionen

- Dokument mit Zeilen, Cursor, Cut/Paste, Auto-Einrueckung.
- Undo/Redo (max. 256 Aktionen), Suche mit Wrap-around, Ersetzen aller Treffer.
- Zeilennummern (`Alt+N`), Zeilenumbruch (`-w`, `Alt+W`), Read-only-Ansicht
  (`-v`, `Alt+V`), Hilfe-Overlay (`Ctrl+G`).
- Statuszeile + Shortcut-Zeile unten (nano-Stil), Blockcursor, Scrollen und
  horizontales Scrollen bei abgeschaltetem Umbruch.
- Dateien bis **256 KiB**, nur UTF-8; groessere Dateien werden mit einer
  Meldung abgelehnt (Arena 768 KiB, keine Panik bei OOM).

### Dateizugriff

Die App bekommt die Kernel-Mount-Tabelle ueber den ABI-v2-`set_data`-Payload
(`RKOSMNT1`, wie `terminal.elf`/`settings.elf`). Lesen: Mounts zuerst
(`/disk/...`), dann Initramfs (`/etc/motd`, ...). Schreiben: nur in einen
writbaren Mount; Initramfs-Pfade melden `read-only filesystem`.

### Prozess-Modell (heute -> Ziel)

Heute laeuft Nano als ELF im Kernel-Adressraum: `rkos_de::app::App::draw`
bekommt einen `rkos_gfx::Framebuffer`, `App::key` die `Key`-Events, `set_data`
den Mount-/Initramfs-Payload. Im Zielbild (`docs/STRUCTURE.md`) ist Nano ein
EL0-Prozess: eigener Framebuffer-View auf `/dev/fb0` (mmap), Tasten von
`/dev/input0`, Dateien ueber VFS-Syscalls, Start via `/init`. Portierbar bleibt
der gesamte Editor-Kern (`doc.rs`, `keymap.rs`, `screen.rs`, `fileio`-Interface);
ersetzt wird nur die App-Huelle (`app.rs`: `App`-Trait, `set_data`,
`Canvas`/`Palette`) durch eine eigene Event-Loop.
`PgUp`/`PgDn` sind reine Dokument-/Cursor-Logik und brauchen keine
Kernel-Schnittstelle.

```text
Oeffnen:  Esc-Menue -> Oeffnen (oder Ctrl+R)  ->  /disk/notiz.txt
Speichern: Esc-Menue -> Speichern (oder Ctrl+O) -> ggf. Dateiname
```

### Tasten

| Taste | Funktion |
| --- | --- |
| `Ctrl+O` | Speichern (bei neuer Datei fragt der Editor nach dem Pfad) |
| `Ctrl+X` | Beenden (fragt bei ungespeicherten Aenderungen `j/n`) |
| `Ctrl+W` | Suchen, naechster Treffer mit Wrap-around |
| `Ctrl+\` | Ersetzen (alle Treffer) |
| `Ctrl+K` / `Ctrl+U` | Zeile ausschneiden / einfuegen |
| `Alt+U` / `Alt+E` | Rueckgaengig / Wiederholen |
| `Ctrl+G` | Hilfe |
| `Ctrl+A` / `Ctrl+E` | Zeilenanfang / Zeilenende |
| `Ctrl+R` | Datei oeffnen |
| `Alt+W`, `Alt+N`, `Alt+I`, `Alt+V` | Umbruch, Nummern, Auto-Indent, Read-only |
| Pfeile, `Home`/`End`, `PgUp`/`PgDn` | Bewegen/Blättern |
| `Esc` | Menue (alle Befehle auch ohne Ctrl-Tasten) |

**Hinweis Tastatur:** Das virtio-Input-Backend und die `Key`-Enum des App-ABI
kennen derzeit nur `Ctrl+C`/`Ctrl+D`/`Ctrl+L`; allgemeine `Ctrl`/`Alt`-Kombis
kommen nicht in der App an. Deshalb ist jeder Befehl zusaetzlich ueber das
`Esc`-Menue erreichbar (Pfeile + Enter, Ziffern springen direkt). Die
`NanoKey::Ctrl`/`Alt`-Pfade sind implementiert und getestet; sie werden aktiv,
sobald das Backend die Kombis liefert.

### Testen

```sh
cd crates/apps/nano && cargo test          # Doku, Keymap, Screen, Save/Load, Undo/Suche
scripts/build-apps.sh                      # packt /apps/nano.elf in system.rkos
```

QEMU-Beleg (durchgefuehrt am 2026-12-03, Kernel mit Initramfs + 16-MiB-FAT32-
Datenplatte):

1. Desktop booten, Terminal oeffnen und `run nano` (damals noch Launcher 6),
2. `hallo aus nano` tippen,
3. `Esc` -> `Speichern unter` -> `/disk/test.txt`,
4. QEMU beenden: Host-FAT-Image enthaelt `TEST.TXT` (15 Bytes,
   `hallo aus nano`),
5. Reboot mit derselben Platte, Terminal oeffnen, `cat /disk/test.txt`
   zeigt `hallo aus nano`.

Screenshot: `build/nano.png` (maximiertes Editorfenster mit Statuszeile
`Gespeichert: /disk/test.txt`). Der Beleg entstand noch mit dem damaligen
Initramfs (`apps.rkos`); heute wird `nano.elf` im `system.rkos` unter
`/apps/nano.elf` ausgeliefert. Als Legacy-App-ABI-Image bleibt es bis zum
Prozess-Port beim alten Layout (Basis `0x5050_0000`).

### Grenzen

- Kein Syntax-Highlighting (syntect ist im Port nicht enthalten).
- Keine Auswahl/Markierung, kein Goto-Line, kein Justify/Spell (NanoRust-
  Nebenbefehle, die im Port bewusst fehlen).
- Dateien muessen UTF-8 sein; Binaerdateien werden abgelehnt.


## Neue App in 5 Minuten

Ausführliche Anleitung inkl. Fallstricken und Debug-Checkliste:
[`APP-PROCESS-PLAYBOOK.md`](APP-PROCESS-PLAYBOOK.md).

1. **Prozess-ELF bauen**: `_start`, Linkadresse `0x60000000`, `surface-client`
   fuer das Fenster (`UnixTransport::connect("/run/de.sock")`,
   `Client::create/buffer/damage/commit`, `poll_event`) und VFS-Syscalls fuer
   Dateien. Vorlage: `crates/apps/terminal-shell` (Event-Loop, `KEY`-Mapping,
   `Vfs`-Fassade, Bump-Allocator, `terminal.ld`). Danach nach
   `/apps/meine-app.elf` ins RKPK-Paket (`docs/PACKAGE.md`) legen.
   Der alte App-ABI-Weg (`--features app`) funktioniert nur noch im
   Kernel-Fallback, nicht fuer vom DE gestartete Prozesse.
2. **Fertig.** Das ELF ist unter `/apps` sofort Shell-Kommando
   (`meine-app`) und wird im Terminal gestartet: `run meine-app`
   (oder direkt `meine-app`). **Das DE-Menü startet keine Apps mehr**;
   `.meta`/`launcher.conf` sind für den Start nicht mehr relevant.
3. **Beliebiges ELF ausserhalb `/apps`**: `run /system/foo.elf`,
   `run /disk/apps/foo.elf` – auch ohne PATH-Eintrag.
4. **Start nur über das Terminal** (`run <name|pfad> [args…]`); für neue
   Oberflaechen gilt das Prozess-/Surface-Muster aus
   [`APP-PROCESS-PLAYBOOK.md`](APP-PROCESS-PLAYBOOK.md).
