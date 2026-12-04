# rkos – Struktur (verbindlich)

Dieses Dokument legt fest, **welcher Code in welche Schicht gehört**. Es ist
keine Empfehlung, sondern ein Gate: `scripts/check-layering.sh` prüft die
Regeln und `scripts/smoke.sh` bricht bei Verstößen ab.

Leitsatz:

> **Der Kernel bootet. Er macht Hardware, Speicher, Zeit, Interrupts und
> Syscall-Transport. Danach startet er `/system/start` im Userland – und alles
> Sichtbare (Desktop, Fenster, Theme, Einstellungen, Apps) lebt dort.**

Der Kernel kennt **keine** Fenster, Farben, Paletten, Layouts, Texte,
Einstellungen, Launcher, Tastatur-Shortcuts oder App-Listen.

Userland und Module kommen aus dem rkos-eigenen **System-Paket**
`system.rkos` (Format **RKPK**); Details und Header:
[PACKAGE.md](PACKAGE.md).

---

## 1. Schichten

| Schicht | Crates | Darf hinein | Darf NICHT hinein |
|---|---|---|---|
| **Kernel-Core** | `kernel/kernel`, `kernel/kernel-boot`, `arch`, `mm`, `log` | Boot, MMU, Heap, Exceptions/IRQ (GIC, Timer, Watchdog), RTC-Zeit, Speicherverwaltung, Syscall-Transport, Prozess-/Thread-Verwaltung, EL0-Start | UI, Theme, Palette, Layout, Fenster, Launcher, Texte, App-Binaries laden, Settings-Politik |
| **Treiber** | `drivers`, `pci`, `usb`, `hid` | MMIO/PCIe, virtio (blk/net/input/gpu/snd), xHCI, HID-Report-Parsing, PL031, GIC-Treiber, Framebuffer-*Zugriff* | Fensterlogik, Compositing, Benachrichtigungen, Sounds-Auswahl |
| **Kernel-Dienste** | `vfs` (nur Kern), `proc`, `syscalls`, `usermode`, `modloader`, `System-Paket`, `linux-abi`, `module-loader` | VFS-**Rahmen** (Mount-Registry, Pfadauflösung, FileTable), Prozesse, Syscalls, ELF-Loader, Modul-Loader | konkrete Dateisystem-Treiber (FAT/ext/…), DE-Politik, Theme, App-UI |
| **Kernel-Module** | `modules/fat32`, `modules/virtio_blk`, `modules/xhci`, … | Dateisystem-Treiber, Bus-/Gerätetreiber, Protokolle – als **ladbare Module** (`*.ko`) mit `module_init`/`module_exit` | Kernel-Core-Code, UI-Politik |
| **Gemeinsame Verträge** | `common`, `app-abi`, `terminal` (Lib), `config` | BootInfo, Structs, ABI-Typen, Parser/Serializer, reine Formatierung | Hardware-Zugriff, Globals mit Seiteneffekten |
| **Userland-Bibliotheken** | `de`, `theme`, `compositor`, `gfx`, `bootsplash`, `audio` | Window-Manager, Compositor/Row-Diff, Paletten, Zeichnen, Splash, Mixer | Kernel-Interna (kein `arch`, kein `mm`) |
| **Userland-Programme** | `apps/*`, `init` | Desktop-Prozess, Terminal, Editor, Sysinfo, Dateien, GameBoy, Einstellungen | Kernel-Code, direkte MMIO-Zugriffe |
| **Werkzeuge/Infra** | `dashboard`, `scripts`, `tools`, `docs` | Tests, Build, Emulator, Doku | – |

---

## 2. Zielarchitektur (Boot)

```
UEFI → Bootloader → kernel.elf
                      │
                      ├─ MMU, Heap, GIC, Timer, RTC, VFS, Prozesse, Syscalls
                      ├─ Treiber: virtio-blk/net/input/gpu/snd, xHCI/HID, PL031
                      └─ startet /system/start (EL0) aus dem System-Paket
                              │
                              ├─ de.elf       (Fenster, Taskbar, Theme, Startmenü)
                              ├─ apps/*.elf   (Terminal, Editor, Sysinfo, …)
                              └─ settings     (Theme, Uhr, Anzeige, Zeitzone)
```

Der Kernel **hostet keinen Desktop** und **lädt keine Apps in seinen eigenen
Adressraum**. Apps sind Prozesse; der Desktop ist ein Prozess; der Kernel
stellt nur Ressourcen bereit:

| Ressource | Schnittstelle |
|---|---|
| Framebuffer | `/dev/fb0` (mmap) – Format/Größe aus `BootInfo` |
| Eingabe | `/dev/input0` (Events: Key, Pointer) |
| Zeit | `clock_gettime`, `/dev/rtc`, Timer-IRQ |
| Dateien | VFS + `open/read/write/ioctl`, Mounts |
| Prozesse | `fork/execve/wait4/exit`, Signale |
| Fenster | **nicht im Kernel** – der Desktop-Prozess besitzt den Framebuffer |

---

## 2b. Geräte- und IPC-ABI (Phase B/C)

Der Kernel stellt nur Ressourcen bereit; Formate sind rohe, feste Little-Endian-
Records. Die kanonische Definition liegt in `crates/linux-abi`
(`abi.rs`, `ioctl.rs`, `mmap.rs`, `poll.rs`, `traits.rs`).

### `/dev/fb0` (nur DE/`/system/start` schreibt)

| Syscall | Verhalten |
|---|---|
| `openat("/dev/fb0", O_RDWR)` | Pseudo-FD; `EACCES` für Nicht-DE, `ENODEV` ohne Framebuffer |
| `ioctl(fd, RKIO_FB_INFO=0x524b1001, &FbInfo)` | 24 B: `width u32, height u32, stride_px u32, format u32, addr u64` |
| `ioctl(fd, RKIO_FB_MODE_GET=0x524b1002, &FbMode)` | 8 B: `width u32, height u32` |
| `ioctl(fd, RKIO_FB_MODE_SET=0x524b1003, &FbMode)` | ramfb: Modus wechseln; GOP: `EOPNOTSUPP`; ungültig: `EINVAL` |
| `ioctl(fd, RKIO_FB_FLUSH=0x524b1004, 0)` | D-Cache für die Surface reinigen (DMA-Scan) |
| `mmap(NULL, stride_px*height*4, PROT_READ|PROT_WRITE, MAP_SHARED, fd, 0)` | mappt `addr` in den Prozess; nur DE mit `PROT_WRITE` |

`format`: `0 = RGB32/XRGB8888`, `1 = BGR32`, `2 = RGB565`. Nach `FBIOSETMODE`
liefert `FBIOGETINFO` die neue Geometrie; der DE muss neu mappen (der Service
erlaubt wiederholtes `mmap` auf demselben FD).

### `/dev/input0` (nur DE liest)

8-Byte-Records, Format identisch zu `rkos_hid::wire`:

```
offset 0: kind   (1=KEY, 2=MOVE absolut, 3=BUTTON, 4=WHEEL)
offset 1: flags  (bit0 pressed/absolute; bits 4-5 source)
offset 2: code   (u16, wire-Keycode/Button)
offset 4: value  (u32, Unicode-Skalar | x|y<<16 | Wheel-Delta)
```

`read()` liefert ganze Records (Vielfache von 8), `O_NONBLOCK` → `EAGAIN` bei
leerer Queue; `poll`/`ppoll` meldet `POLLIN`, wenn Events anstehen. Der Kernel
interpretiert keine Tasten und wendet keine Fokus-/Fensterpolitik an.

### Shared Memory und IPC (Mini-Surface)

| Syscall | NR | Zweck |
|---|---:|---|
| `memfd_create(name, MFD_CLOEXEC=1)` | 279 | anonymes Shm-Objekt, `ftruncate(fd, len)` (NR 46) setzt die Größe |
| `mmap(..., MAP_SHARED, memfd, 0)` | 222 | Puffer im Client; der DE liest ihn über den per `SCM_RIGHTS` übergebenen FD |
| `socket(AF_UNIX=1, SOCK_SEQPACKET=5, 0)` | 198 | Verbindung zu `/run/de.sock` |
| `bind` / `listen` / `accept` / `connect` | 200 / 201 / 202 / 203 | DE-Server bzw. Client |
| `socketpair` | 199 | Test/Debug |
| `sendmsg` / `recvmsg` + `SCM_RIGHTS` | 211 / 212 | Nachrichten + FD-Weitergabe |
| `poll` / `ppoll` | 7 / 73 | nonblocking Event-Loop |
| `fork`/`clone` / `execve` / `wait4` | 220 / 221 / 260 | Prozesse; `execve` ersetzt das aktuelle Image im selben Prozess |

Nachrichtenformat des Surface-Protokolls: 8-Byte-Kopf `u16 type; u16 flags;
u32 len` + Payload (siehe `docs/SURFACE.md`). Der Kernel kennt weder Surface-IDs
noch Fenster; er transportiert nur Bytes und FDs.

### Start

Der Kernel mountet das RKPK-Systempaket, öffnet `/dev/fb0`/`/dev/input0` als
Ressourcen und startet **`/system/start`** als ersten EL0-Prozess. Alles Sichtbare
(Desktop, Fenster, Theme, Apps) läuft in Userland.

## 3. Harte Regeln (Gate)

1. `crates/kernel/**` darf **nicht** von `rkos-de`, `rkos-theme`,
   `rkos-compositor`, `rkos-bootsplash`, `rkos-gfx` (Zeichnen) oder
   `rkos-app-abi` abhängen. Erlaubt: `common`, `arch`, `mm`, `log`,
   `drivers`, `pci`, `usb`, `hid`, `vfs`, `proc`, `syscalls`, `usermode`,
   `modloader`, `System-Paket`, `config`, `terminal` (nur Parser/Typen).
2. Keine Farb-Literale (`0xRRGGBB`), keine Paletten, keine Theme-Namen, keine
   UI-Texte im Kernel.
3. Keine App-spezifischen IDs, Launcher-Listen, Tastatur-Shortcut-Tabellen im
   Kernel.
4. Treiber kennen nur Register und Protokolle, keine Fenster/Politik.
5. Userland-Bibliotheken dürfen nicht auf `arch`/`mm` zugreifen; sie sprechen
   ausschließlich über Syscalls/ABI.
6. Überschreitungen nur mit `// LAYERING-ALLOW: <Grund>` und Eintrag in
   `docs/STRUCTURE.md` (Abschnitt 6) – nie stillschweigend.

---

## 3a. Kernel-Module (verbindlich)

Der Kernel enthält **keine** Dateisystem- oder Bustreiber-Logik. Er enthält nur
den **Rahmen** und lädt Module aus dem System-Paket:

```
/system
├── start
├── de.elf
└── modules/
    ├── fat32.ko      ← FAT32-Treiber (rkos-fs-fat32)
    ├── virtio_blk.ko ← Block-Device-Treiber (später)
    └── xhci.ko       ← USB (später)
```

**Modul-ABI** (`crates/module-abi`):

```rust
#[repr(C)]
pub struct ModuleHeader {
    pub magic: u32,          // "RKM1"
    pub abi_version: u32,    // 1
    pub name: *const u8,
    pub init: extern "C" fn(*const KernelApi) -> i32,
    pub exit: extern "C" fn(),
}

#[repr(C)]
pub struct KernelApi {        // nur diese Funktionen sind fuer Module sichtbar
    pub log: extern "C" fn(*const u8),
    pub register_fs: extern "C" fn(*const u8, *const FsOps) -> i32,
    pub unregister_fs: extern "C" fn(*const u8) -> i32,
    pub alloc: extern "C" fn(usize, usize) -> *mut u8,
    pub free: extern "C" fn(*mut u8, usize),
    pub mmio_map: extern "C" fn(u64, usize) -> *mut u8,
    pub now_ms: extern "C" fn() -> u64,
}
```

Regeln:

1. Module sind **relocatable ELF** (`ET_REL`, `aarch64`), werden vom
   `module-loader` in den Kernel-Adressraum geladen, gegen `KernelApi`
   symbolaufgelöst und über `init()` gestartet.
2. Module bekommen **nur** `KernelApi` – keine Kernel-Interna, keine
   UI-Typen, keine direkten Globals.
3. Der Kernel-**VFS-Rahmen** kennt nur `FsOps` (open/read/write/readdir/stat/
   mkdir/unlink/rename/fsync) und eine Mount-Registry. **FAT32 liegt
   ausschließlich im Modul `fat32.ko`.**
4. Fehlt ein Modul, bleibt der Kernel bootfähig (nur System-Paket/TmpFs).
5. Module werden im System-Paket mitgeliefert (`/modules/*.ko`), vom Bootloader
   unverändert durchgereicht.

---

## 4. Besitz (wer ändert was)

| Bereich | Agent |
|---|---|
| Kernel-Core, Boot, `/system/start`-Start, `module-abi`/`module-loader` | Vulcan (`kernel-core`) |
| Bootloader/Handoff | Boots (`uefi-boot`) |
| Arch/MMU/IRQ/Timer | Helios (`fbconsole`) |
| Treiber, PCIe/USB/HID | Helios (`fbconsole`), Compass (`mouse-driver`) |
| VFS-Rahmen + `modules/fat32`, Prozesse, Syscalls, EL0 | Archive (`vfs`), Conductor (`proc`), Gatekeeper (`syscalls`), Frontier (`usermode`) |
| DE, Fenster, Startmenü | Wright (`de-wm`), Prism (`de-flicker`) |
| Theme/Palette | Wright (`de-wm`) – **nie** Kernel |
| Apps | Daedalus (`de-apps`), Scribe (`term-core`) |
| Audio (Mixer/Töne) | Helios (Treiber) + Userland-Mixer |
| Packaging/Website | Portal (`web-emu`) |
| Doku/Struktur | Lead |

---

## 5. Migrationsplan (von heute nach Ziel)

| Phase | Inhalt | Abnahme |
|---|---|---|
| **A – Gate** | Kernel-Abhängigkeiten auf `rkos-de`/`theme`/`compositor` entfernen; `check-layering.sh` verschärfen; Kernel ruft nur noch „Framebuffer zeichnen und flushen" | `LAYERING: OK`, Kernel baut ohne UI-Crates |
| **A2 – Modul-Loader + FAT als Modul** | `crates/module-abi` + `module-loader`; FAT32 aus `rkos-vfs` nach `crates/modules/fat32` verschieben; Kernel-VFS nur noch Rahmen; `/modules/fat32.ko` laden | Boot mit `fat32.ko`, `/disk` funktioniert; ohne Modul nur System-Paket; `cargo tree` zeigt kein FAT im Kernel |
| **B – Framebuffer als Gerät** | `/dev/fb0` + mmap, `/dev/input0` (Key/Pointer-Events), `/dev/rtc`; Kernel liefert nur Rohdaten | Testprogramm im Userland zeichnet Pixel und liest Tasten |
| **C – Desktop als Prozess** | `de.elf` (mit Theme/Compositor/Startmenü) startet als `/system/start`-Kind, besitzt Fenster und präsentiert über `/dev/fb0` | Desktop läuft ohne Kernel-DE-Code; `desktop`-Modul aus Kernel entfernt |
| **D – Apps als Prozesse** | Apps werden per `fork/execve` gestartet (kein Modloader im Kernel), App-ABI wird Syscall-ABI | Terminal/Editor/Einstellungen laufen als eigene Prozesse |
| **E – Aufräumen** | `modloader`, `appfs`, `fbcon`, `gfx_demo`, Splash aus dem Kernel entfernen; Kernel < ~2.000 Zeilen Glue | `docs/PLAN.md` Phase 5 abgeschlossen |

Bis Phase C gilt: der Kernel darf `render_present` aufrufen, aber **keine**
UI-Politik enthalten (kein Theme, keine Settings-Formatierung, keine
Launcher-Liste, keine Shortcuts).

---

## 6. Ausnahmen (Whitelist)

| Datei | Grund | Ablauf |
|---|---|---|
| _(derzeit keine)_ | | |

Der Kernel darf **keine** UI-Abhängigkeiten mehr haben. Ausnahmen sind nur
zulässig, wenn gleichzeitig ein `// LAYERING-ALLOW: <Grund>` im Code steht und
hier eine Zeile mit Ablaufdatum ergänzt wird. Ziel ist eine leere Tabelle.

---

## 7. Prüfung

```bash
scripts/check-layering.sh     # muss "LAYERING: OK" ausgeben
scripts/smoke.sh --full       # enthält den Gate-Check als Pflicht
```

Verstöße werden mit `Datei:Zeile: Grund` gemeldet.

**Baseline-Mechanik (Migration):** `scripts/layering-baseline.txt` listet die
heute noch vorhandenen Verstöße (Kernel hängt an `rkos-gfx`, `rkos-de`,
`rkos-audio`, …). Der Gate-Check bricht nur bei **neuen** Verstößen ab; bekannte
werden als `BASELINE: N bekannte Verstoesse` gemeldet. Jede Phase muss die Liste
verkleinern; Ziel ist eine **leere Baseline** und `LAYERING: OK` ohne Zusatz.

Regeln für Agents:

1. Neue Abhängigkeiten/Referenzen, die gegen Abschnitt 3 verstoßen, sind
   verboten – auch wenn ähnliche Verstöße in der Baseline stehen (Baseline ist
   dateigenau, nicht projektweit).
2. Wer eine Datei aus der Baseline anfasst, entfernt ihren Eintrag, sobald der
   Verstoß weg ist (`scripts/layering-baseline.txt` kürzen).
3. Die Baseline darf **nie** wachsen; ein PR, der sie vergrößert, ist abgelehnt.
