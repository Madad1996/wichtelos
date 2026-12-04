# Architektur

## Schichtenmodell

```
+----------------------------------------------------------------------+
| Userland (EL0, opt-in `linux-abi`)                                   |
|   BusyBox / hello / syscall-hello, SVC-Syscall-ABI                    |
+----------------------------------------------------------------------+
| Linux-ABI-Bruecke (nur mit Feature `linux-abi` gelinkt)              |
|   rkos-usermode (ELF/EL0), rkos-syscalls, rkos-vfs, rkos-proc,       |
|   rkos-linux-abi (Syscall-Nummern, Errno, UserMemory/Console)        |
+----------------------------------------------------------------------+
| Desktop-Environment     rkos-de: WM, Taskbar, Launcher, Apps         |
|                         rkos-compositor: Backbuffer, Dirty-Rects     |
|                         rkos-gfx: Framebuffer, Font, 2D-Primitive    |
| Boot-Screen             rkos-bootsplash: Logo, Stages, Fortschritt   |
+----------------------------------------------------------------------+
| Kernel (EL1)            Prozess-Supervisor, VFS-Rahmen, Heap, MMU,   |
|                         Exceptions, Timer, Treiber, Modloader,       |
|                         Syscall-Transport                           |
+----------------------------------------------------------------------+
| Hardware                PL011 UART, Generic Timer, ramfb,           |
|                         virtio-mmio/input (GIC geplant)              |
+----------------------------------------------------------------------+
| Firmware (nur Boot)     EDK2-UEFI: Bootloader, ELF-Load, Handoff     |
| Blockgeraete            virtio-blk: ESP (Boot) + Datenplatte `/disk`  |
+----------------------------------------------------------------------+
```

## Crates und Verantwortlichkeiten

Die Kernmodule (in der Reihenfolge der Schichten) und die Kompatibilitäts-
Crates. Alle Crates sind eigenständige Workspaces; die Zielspalte sagt, für
welche Targets sie gebaut werden.

| Crate | Ziel | Verantwortung |
|---|---|---|
| `rkos-log` | beide | Log-Senke (Funktionszeiger, einmal installiert) |
| `rkos-arch` | `aarch64-unknown-none` | EL/DAIF, Generic Timer, FDT, Exception-Vektoren |
| `rkos-mm` | `aarch64-unknown-none` | 4-Level-MMU, Page-Table-Pool, Heap, RAM-Erkennung |
| `rkos-drivers` | `aarch64-unknown-none` | PL011, fw_cfg/ramfb, virtio-mmio/input, Cache-Ops |
| `rkos-terminal` | Host + beide | `TextIo`-Trait, Line-Editor, Shell, Kommandos, RAMFS, `fetch` |
| `rkos-gfx` | Host + `-none` | `Framebuffer`, Farben, Linien/Kreise/Rechtecke, 8x16-Font |
| `rkos-bootsplash` | Host + `-none` | Boot-Logo, sechs Stages, Fortschrittsbalken (ramfb/GOP) – **Ziel: Userland (`de.elf`), aktuell noch Migration im Kernel-Bootpfad** |
| `rkos-de` | Host + `-none` | Window-Manager, Taskbar, Launcher, Overlay (Apps liegen in `crates/apps/*`); läuft im DE-Prozess |
| `rkos-compositor` | Host + `-none` | Doppelter Backbuffer, zeilenweiser Diff, Dirty-Rects vor dem ramfb-Copy |
| `rkos-app-abi` | beide | Stabile C-ABI (`rkos_app_exports`) zwischen Kernel und App-ELFs |
| `rkos-apps/terminal`, `-sysinfo`, `-files` | `-none` | App-ELFs im RKPK-Paket (`/apps`), Start per `execve` |
| `rkos-apps/rt` | `-none` | Freestanding Runtime-Glue der App-ELFs (Bump-Allocator, ABI-Adapter) |
| `rkos-modloader` | Host + `-none` | ELF-Loader und ABI-Adapter für App-Binaries |
| `rkos-initramfs` | Host + `-none` | **Compat** ustar-Reader/Builder (nicht mehr im Produktions-Bootpfad) |
| `rkos-pkg` | Host + `-none` | RKPK-Systempaket `system.rkos` (build/open/lookup/list) |
| `rkos-kernel-core` | `aarch64-unknown-none` | Glue: Bootsequenz, MMU/Heap/Timer, Module, `/system/start` im EL0 |
| `rkos-kernel-boot` | `aarch64-unknown-none` | `_start`, Stack/BSS/`VBAR_EL1`, Linker-Layout, Panic-Handler |
| `rkos-bootloader` | `aarch64-unknown-uefi` | Boot-Menü, UEFI-Konsole, ELF-Loader, RKPK-System-Paket-Load, `ExitBootServices` |
| `rkos-common` | beide | ABI-Typen: `BootInfo` (v3 mit RKPK `package_base/size`), `MemoryMap`, `FrameBuffer` |
| `rkos-linux-abi` | Host + `-none` | Linux-Syscall-Nummern, `Errno`, `UserPtr`/`UserMemory`, Traits |
| `rkos-syscalls` | Host + `-none` | Syscall-Tabelle und `dispatch` (Memory, I/O, Prozess, Zeit) |
| `rkos-vfs` | Host + `-none` | VFS-Rahmen: Mounts, RKPK/`PkgFs`, TmpFs, Overlay, ModuleFs, DevFs, TTY, File-Table |
| `rkos-proc` | Host + `-none` | Prozesstabelle, kooperativer Scheduler, Signale, fork/exec/wait |
| `rkos-usermode` | Host + `-none` | EL0-Runner: ELF-Loader (ET_EXEC/ET_DYN), User-Space, Stack/Auxv, SVC |

## Bootkette im Detail

```
  EDK2 (AAVMF_CODE.fd)
   │  liest FAT32-ESP, startet \EFI\BOOT\BOOTAA64.EFI
   ▼
  Bootloader  main()                              crates/bootloader/src/main.rs
   │  helpers::init (Allokator, Logger, Panic)
   │  boot_menu(): 5 s, k = Kernel, t = UEFI-Terminal
   ▼  kernel::boot_kernel()
   │  1. Simple File System öffnen, \EFI\BOOT\rkos-kernel.elf lesen
   │  2. ELF64 prüfen (AArch64, ET_EXEC, PT_LOAD)
   │  3. Segmente per AllocatePages(Address) nach 0x4020_0000 laden
   │  4. BootInfo bauen (Memory-Map aus UEFI, GOP-Framebuffer, cmdline)
   │  5. Cache-Clean für Kernel/System-Paket/BootInfo; ExitBootServices(map_key)
   │  6. Low-RAM-Trampoline (0x40F00000-Bereich):
   │     - Default: MMU-on, bei EL2 vorher HCR_EL2/CPACR_EL1/CNTHCTL_EL2 setzen
   │       und per eret nach EL1 wechseln (UTM/HVF); Kernel uebernimmt die
   │       aktive Identity-Map und baut TTBR0/TTBR1 in mmu::init neu
   │     - Fallback `handoff-mmu-off`: DAIF maskieren, MMU/Caches aus,
   │       dc civac/ic iallu, dsb/isb (nur Debug/EL1)
   ▼  enter_trampoline(): x0 = BootInfo, x1 = Kernel-Entry, Sprung nach 0x4020_0000
  _start                                        crates/kernel/kernel-boot/src/boot.rs
   │  MPIDR-Check: nur Affinität 0 setzt SP/BSS/VBAR; weitere vCPUs parken
   │  SP = __stack_top, .bss = 0, VBAR_EL1 = rkos_vectors
   ▼  kmain(boot_info)
  kernel_main(boot_info)                        crates/kernel/kernel/src/lib.rs
   │  1. PL011 initialisieren, Timer melden, MPIDR des geparkten Secondary loggen
   │  2. BootInfo validieren (Magic "RKOSBINF", Version, RAM-Grenzen)
   │  3. MMU: 4-Level, 48-bit VA, identity + high-half, RAM-Größe dynamisch
   │  4. Heap (20 MiB), Notbildschirm-Hook, Uhr (PL031/CNTPCT)
   │  5. Watchdog/GIC (100 Hz), Module laden (`/modules/*.ko`), `/disk` mounten
   │  6. `process::run`: RKPK-Paket mounten, `/dev/fb0` + `/dev/input0`,
   │     `/system/start` als PID 1 im EL0 starten
   │  7. nach dem Exit/Fehlschlag: UART-Notkonsole (Rescue-Shell)
```

### Wer zeichnet was?

Verbindlich: Der Kernel bootet nur und startet `/system/start`; alles
Sichtbare gehört in den DE-Prozess (`de.elf`).

| Phase | Ort |
|---|---|
| UEFI-Textmenü | Bootloader `boot_menu()` (UEFI-Konsole) |
| `BootInfo.framebuffer` | Bootloader liest GOP und übergibt nur den Deskriptor |
| Splash, Desktop, WM, Theme, Launcher | `de.elf` über `/dev/fb0` (RKIO, mmap) |
| Apps laden/starten | Userland (`clone`+`execve`; Startmenü oder Terminal-`run`) |
| Terminal/Shell | Terminal-App als Surface-Client; UART-Shell nur als Fallback |
| Notbildschirm (Kernel-Panic, OOM, Paket-/Startfehler) | Kernel `emergency.rs` (roher Framebuffer, eigener 8x16-Font), keine Allokation |
| UART-Shell / UEFI-Terminal | bleibt Fallback für Rettung/Debug |

Der Bootloader ist bewusst **UI-frei**: keine Splash-, DE-, Theme- oder
GFX-Logik, kein Zeichnen. Er zeigt nur das UEFI-Textmenü, liest das Kernel-ELF
und liefert BootInfo (inkl. Framebuffer-Deskriptor) an den Kernel.

**MMU-Übergabe:** Der Default-Handoff lässt die Firmware-MMU **an** und springt über
einen Low-RAM-Stub (der UEFI-Image-Base kann auf HVF/UTM bei ~5 GiB liegen, wo ein
Instruction-Fetch nach `SCTLR_EL1.M=0` nicht mehr funktioniert). Läuft der Gast auf
EL2 (UTM/QEMU mit `virtualization=on`), setzt der Stub HCR_EL2.RW/IMO/FMO/AMO,
CPACR_EL1 und CNTHCTL_EL2 und wechselt per `eret` nach EL1. Der Kernel übernimmt die
aktive Identity-Map und ersetzt in `mmu::init` TTBR0/TTBR1/TCR/MAIR; die MMU wird
dabei nie abgeschaltet. Der alte MMU-off-Pfad bleibt nur als explizites Debug-Feature
`handoff-mmu-off` (EL1) erhalten.

**Hinweis Front-Framebuffer:** `kernel/src/lib.rs` wählt zuerst QEMU `ramfb`;
ohne `ramfb` (UTM/macOS, echtes UEFI) kommt der GOP-Framebuffer aus
`BootInfo.framebuffer`. Liegt er in einem PCI-BAR, wird er als Device-Speicher
identity-gemappt; BGRX-GOPs werden ohne den XRGB-only-Compositor direkt
gerendert (korrekte Farben), RAM-GOPs nutzen den normalen Cache-Flush.

**Hinweis `linux-abi`:** Das Cargo-Feature ist nur noch ein historischer Name
und standardmäßig aus; der EL0-Pfad (`process.rs`) wird immer gebaut. Der
Kernel startet `/system/start` aus dem RKPK-Paket; fehlt es, bleibt die
UART-Notkonsole. Ein `/init` oder ein In-Kernel-Desktop existiert nicht mehr.
Details: [PROCS.md](PROCS.md), [LINUX-ABI.md](LINUX-ABI.md).

**Warum `ExitBootServices`?** Danach gehört die Hardware dem Kernel. Es gibt keine
Firmware-Callbacks mehr; UEFI-Runtime-Dienste sind nur noch über `RuntimeServices`
erreichbar und werden im Kernel nicht benutzt (Reboot/Uhrzeit gibt es nur im Bootloader).

## Bootscreen (`rkos-bootsplash`)

> **Historisch:** Der Kernel zeichnet keinen Bootscreen mehr. Den Splash
> (Logo + Version, ~400 ms, per `splash=0` abschaltbar) zeichnet `de.elf` beim
> Start; `rkos-bootsplash` ist kein Teil des Kernel-Bootpfads. Die folgenden
> Stage-/Hold-Details beschreiben den früheren Kernel-Splash und gelten nur
> noch für den historischen `bootsplash-test.sh`-Pfad.

Seit dem Splash-Umbau malt der Kernel statt der früheren `gfx_demo`-Panels
einen Bootscreen: großes `rkos`-Logo, sechs Boot-Stages mit Haken/Spinner,
Fortschrittsbalken, Version + Commit und eine `boot in X ms`-Zeile. Das Crate
`rkos-bootsplash` hängt nur von `rkos-gfx` und `rkos-log` ab und zeichnet in
einen übergebenen `Framebuffer`; es kennt weder MMIO noch ramfb/GOP.

```rust
Splash::new(fb: Framebuffer) -> Option<Splash>   // akzeptiert >= 640x480
Splash::stage(idx: u8, label: &str)             // 0..=5, markiert Stages als erledigt
Splash::fail(label: &str)                       // roter Fehlerbanner + [!]
Splash::boot_ms(ms: u64)                        // "boot in X ms"
Splash::framebuffer(&self) -> &Framebuffer      // fuer ramfb::flush
```

**Framebuffer-Auswahl** (`kernel/src/lib.rs::init_boot_framebuffer`):

1. `drivers::ramfb::init(1024, 768)` (QEMU virt, `-device ramfb`).
2. sonst der GOP-Framebuffer aus `BootInfo.framebuffer` des UEFI-Bootloaders,
   sofern `base`/`size` im identity-gemappten RAM liegen, `stride >= width`
   und das Format RGBX/BGRX ist; sonst wird der Splash still übersprungen.
   Ein GOP-Framebuffer außerhalb des gemappten RAMs wird geloggt und **nicht**
   blind dereferenziert (eine spätere MMIO-GOP-Erweiterung kann das in
   kernel-core nachziehen).
3. Ohne Framebuffer (direkter `-kernel`-Boot ohne ramfb) bleibt der UART-Pfad
   unverändert; der Splash wird ohne Verzögerung übersprungen.

**Stages** (`rkos-bootsplash::STAGE_LABELS`):

| idx | Label | Kernel-Punkt | Hold nur mit `splash-hold` |
|---|---|---|---|
| 0 | `UEFI` | nach Heap/Framebuffer-Init | - |
| 1 | `Kernel` | nach Heap/Framebuffer-Init | - |
| 2 | `MMU` | nach Heap/Framebuffer-Init | 600 ms |
| 3 | `Treiber` | nach `virtio-input` | - |
| 4 | `Dateisystem` | nach Paket-Mount/`/disk` | 600 ms |
| 5 | `Desktop` | vor Watchdog/Frontend | 400 + 250 ms |

**Der Default-Build hat keine künstlichen Haltezeiten.** Die Stages werden
sofort weitergegeben; ist ein Wechsel zu schnell zum Sehen, ist das gewollt.
Das Test-Feature `splash-hold` (Default **AUS**) fügt die oben genannten
Haltezeiten nur für reproduzierbare Screenshots hinzu;
`scripts/bootsplash-test.sh` baut dafür einen separaten Test-Kernel
(`--features splash-hold`). Im Default setzt Stage 5 die Bootzeit kurz vor dem
Frontend und läuft sofort weiter; nur mit `splash-hold` bleibt sie 250 ms
sichtbar. Der bisherige `gfx_demo`-Aufruf ist entfernt; das Modul bleibt als
Zeichenbeispiel im Kernel verfügbar, wird im Boot aber nicht mehr verwendet.

**Messung:** `bootsplash: desktop at <X> ms` im Serienlog ist die Kernel-Uptime
kurz vor dem Desktop. Ohne Holds liegt sie bei ca. **80 ms** (QEMU TCG, je nach
Host; gemessen 84-88 ms); mit dem reinen Test-Feature `splash-hold` bei ca.
**1,7 s** (gemessen 1693-1698 ms). Der Test vergleicht beide Werte und stellt
sicher, dass X deutlich kleiner ist; die Wanduhrzeit ab QEMU-Start ist wegen des
Emulator-/TCG-Starts zusätzlich höher. Details und Screenshots:
`scripts/bootsplash-test.sh`, `docs/TESTING.md` Abschnitt 4a.

## Speicherlayout (QEMU virt, 4 GiB)

| Bereich | Verwendung |
|---|---|
| `0x0000_0000`–`0x0A00_0000` | MMIO: GICD/GICC, PL011, RTC, virtio-mmio, PCIe |
| `0x4000_0000` | RAM-Basis (`RAM_BASE`) |
| `0x4020_0000` | Kernel-Linkadresse (`KERNEL_BASE`, 2 MiB über RAM-Basis) |
| `0x4020_0000` + `__kernel_end` | Kernel-Image, `.bss` (Heap 20 MiB, Page-Table-Pool 512 KiB, ramfb 3 MiB) |
| unter `0x5000_0000` | BootInfo + System-Paket (`system.rkos`, vom Bootloader) |
| `0x5000_0000`–`0x5060_0000` | App-Fenster (RWX): terminal, sysinfo, files, settings, nano (je 1 MiB Slot) |
| `/disk` (VFS) | FAT32 auf dem zweiten virtio-blk-Geraet; Kernel waehlt nicht-ESP per `/EFI`-Scan |
| Shell-Mount `/disk` | `MountFs`-Adapter (`DiskMount`) ueber dem VFS; Schreiben/`mkdir`/`rm` persistieren auf der Platte |
| Heap-Ende … RAM-Ende | freier RAM (Frame-Allocator geplant) |
| `0x4000_0000 + RAM` | RAM-Ende, dynamisch erkannt |

Virtueller Adressraum (wenn MMU aktiv):

| Fenster | Inhalt | Attribute |
|---|---|---|
| `0x0000_0000`–`0x0A00_0000` | MMIO-Fenster (identity) | Device-nGnRnE, PXN/UXN |
| `0x4000_0000`–`0x4000_0000 + RAM` | RAM (identity, TTBR0) | Normal WBWA, Kernel RWX |
| `0xFFFF_0000_0000_0000 + pa` | High-Half-Alias (TTBR1) | Normal WBWA, teilt sich die L2-Tabellen mit TTBR0 |

## Datenfluss einer Tastatureingabe

1. **QEMU**: VNC-/PS/2-Eingabe → virtio-input-Device (`-device virtio-keyboard-device`).
2. **Treiber**: `drivers/virtio_mmio.rs` (Queue, Doorbell) + `drivers/virtio_input.rs`
   (Event-Buffer, Linux-Keycodes) → `Key` (aus `rkos-terminal::io`).
3. **Transport**: `process.rs` liest `/dev/input0` (8-Byte-Records) und
   liefert sie an den DE; die UART-Shell ist nur der Fallback ohne DE.
4. **DE**: `Desktop::handle_key` → fokussierte `App::key` bzw. Surface-`KEY`.
5. **Anzeige**: `Desktop::render` malt in den RAM-Backbuffer; der
   `rkos-compositor` diff't gegen den RAM-Front-Schatten, kopiert nur geänderte
   Zeilen nach `/dev/fb0` (MMIO, volatile) und `FBIOFLUSH` reinigt den Cache →
   QEMU/VNC zeigt das Bild. Details: [GRAPHICS.md](GRAPHICS.md).

## Ausgabe einer Shell-Zeile

1. `Shell::execute_line` (rkos-terminal) → Kommando aus `COMMANDS`.
2. Kommando schreibt über `TextIo::write` (Trait) ASCII-Bytes.
3. Backend: im Betrieb die Terminal-App (Zeichen-Grid im Surface-Fenster);
   die UART-Notkonsole (PL011) ist der Rescue-Fallback ohne DE. Ein
   Kernel-`DualIo`/fbcon gibt es nicht mehr.

## Dateisysteme

`rkos-vfs` ist die einzige Dateisystem-API; Shell/DE/Apps, die Linux-ABI-Schicht
und der Kernel mounten denselben Namensraum:

| Mount | Backing | Schreibbar | Persistent |
|---|---|---|---|
| `/` | RKPK-Systempaket (lower, read-only) + TmpFs (upper) über `OverlayFs` | ja, Copy-up nach RAM | nein (nur das Paket) |
| `/tmp`, `/run` | `TmpFs` | ja | nein (RAM) |
| `/dev` | `DevFs` (`console`, `null`, `tty`) | Geraete-Semantik | — |
| `/disk` | FAT32-Modul (`fat32.ko`) ueber `ModuleFs`/`FsOps` | ja | ja |

**Mount-Aufloesung.** Der laengste passende Mount-Punkt gewinnt
(`/tmp/x` → `/tmp`, `/disk/a` → `/disk`, sonst `/`). Beim Mounten wird der
Mount-Punkt im Eltern-Dateisystem als Verzeichnis angelegt, sofern dieses
schreibbar ist; dadurch erscheinen `tmp`, `run`, `dev` und `disk` in
`list("/")`, auch wenn das RKPK-Paket sie nicht enthaelt.

**Overlay.** `/` ist ein Union-Mount: Lesen kommt aus der Upper-Schicht, wenn
die Datei dort existiert, sonst aus dem RKPK-Paket. Der erste Schreibzugriff auf
eine Lower-Datei kopiert sie in die Upper-`TmpFs` (Copy-up); Loeschen legt einen
Whiteout an, ohne das RKPK-Paket zu veraendern. Verzeichnisse werden gemerged
(Upper gewinnt bei Namenskonflikten). Damit ist `/etc` zur Laufzeit aenderbar,
waehrend das Paket unveraendert bleibt.

**Persistenz.** `TmpFs` und die Overlay-Upper-Schicht sind fluechtig. Der
FAT32-Treiber liegt **nicht** im Kernel, sondern im ladbaren Modul `fat32.ko`
(`crates/modules/fat32`, `rkos-fs-fat32`); der VFS-Rahmen kennt nur die
`FsOps`-Tabelle und mountet sie ueber `Vfs::mount_module`/`mount_disk_module`.
Das Modul arbeitet mit einem Write-back-Sektor-Cache; `fsync`/`unmount`
schreiben dirty Sektoren und den Geraete-Cache zurueck. FAT32 unterstuetzt BPB,
Cluster-Ketten, 8.3- und LFN-Eintraege, Anlegen/Loeschen/Umbenennen sowie
Cluster-Allokation; nicht unterstuetzt sind FAT12/16, exFAT, Zeitstempel und
FSInfo-Freizaehler.

**Rechte.** Es gibt noch keine UID/GID- oder ACL-Pruefung. `stat` liefert
Typbits plus feste Rechte (`0755` fuer Verzeichnisse, `0644` fuer Dateien);
das Paket speichert nur das executable/read-only-Flag, keine feineren Rechte.

**Module statt Treiber im VFS.** Der Kernel implementiert `KernelApi` (v. a.
`register_fs`, `alloc/free`, `log`, `block`); Module sehen ausschliesslich diese
Tabelle und `FsOps`. `fat32.ko` oeffnet das Daten-Blockgeraet als `disk0` ueber
`BlockApi` (512-Byte-Sektoren) und registriert seine `FsOps` als `fat32`.
Der VFS-Rahmen mountet nur noch per Name (`mount_disk_module("fat32")`); ohne
Modul bleibt `/disk` unmountbar, der Boot laeuft mit Paket/TmpFs weiter.
Gebaut wird das Modul mit `crates/modules/fat32/build-module.sh` zu einem
relocatable AArch64-ELF (`build/modules/fat32.ko`).

**Pfad-API.** Fuer Dateimanager/Apps ohne File-Table: `read_file`,
`write_file`, `list`, `rename`, `remove`, `mkdir`, `create`, `fsync` direkt auf
`Vfs`.

## Modulgrenzen (wer darf was)

- `rkos-arch` und `rkos-drivers`: **nur** hier MMIO/Systemregister. Alles andere
  arbeitet über `Framebuffer`, `TextIo`, `Key`, `Uart`.
- `rkos-mm`: Page-Tables und Heap; `heap` ist der einzige `#[global_allocator]`.
- `kernel/src/process.rs`: einziger Ort, der `rkos-usermode`, `rkos-syscalls`,
  `rkos-vfs`, `rkos-proc` und `rkos-linux-abi` kennt; der Prozess-Supervisor
  (EL0, `/system/start`, Syscall-Arme) ist immer gebaut.
- `kernel/src/process_api.rs`: Prozess-/Space-Slots, Restart-Teardown.
- `console.rs`: UART-Notkonsole; es gibt keinen In-Kernel-Desktop und kein
  fbcon-Frontend mehr.
- `rkos-terminal`, `rkos-gfx`, `rkos-de`, `rkos-compositor`: plattformunabhängig,
  kein MMIO und keine Bootloader-Abhängigkeit; laufen im DE-Prozess bzw. in
  Apps.
- `rkos-modloader` / `rkos-pkg` / `rkos-apps/*`: Modul- und App-Pfad; der
  Kernel bindet Apps ausschließlich über `execve` ein.
- Der Bootloader importiert **nur** `rkos-common` + `rkos-terminal` (Boot-Menü/
  Shell), keinen Kernel-Code.

## Schichtregeln (verbindlich)

Diese Regeln werden mechanisch durch `scripts/check-layering.sh` geprüft; der
Check ist Pflicht in `scripts/smoke.sh` (Default und `--full`). Ein Verstoß
bricht den Smoke-Test mit `LAYERING: FAIL` und Datei:Zeile ab.

- **Kernel = Hardware, MMU, IRQ, Zeit, Speicher, Syscall-Transport.** Keine
  UI-Politik: keine Farben, Themes, Paletten, Layouts oder UI-Texte im
  Kernel-Crate.
- **UI-Politik gehört `rkos-theme`/`rkos-de`.** Apps zeichnen in ihre
  Surface-Puffer; der Kernel kennt keine App-Interna und keine UI.
- **Der Kernel hostet keinen Desktop.** Er stellt `/dev/fb0` (mmap, RKIO) und
  `/dev/input0` bereit und startet `/system/start`; alles Sichtbare macht
  `de.elf` (Backbuffer, Row-Diff, Direct-Surface).
- **Verboten im Kernel:** `rkos_de::theme`, `rkos_theme::`, `Palette`, `Rgb`
  (Theme-Typen), `rkos_compositor`, `rkos_bootsplash`-Farbtabellen sowie
  `0xRRGGBB`-Farb-Literale in `kernel/src/**`. Ausnahmefälle müssen mit
  `// LAYERING-ALLOW: <Grund>` markiert sein; `gfx_demo.rs` ist als
  Bring-up-Demo fest whitelisted.
- **Präsentation:** Der DE ruft `Desktop::render_present(fb, cursor)` auf und
  macht Cache-Pflege (`FBIOFLUSH`); die zurückgegebenen Bytes werden als
  `present_kb` geloggt. Double-Buffering, Dirty-Rects und Compositing sind
  DE-Politik (`crates/de` darf `rkos-compositor` nutzen) und gehören nicht in
  den Kernel.
