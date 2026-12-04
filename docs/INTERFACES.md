# Schnittstellen zwischen den Komponenten

Wer ruft wen, mit welchen Typen. Jede Schnittstelle ist ein stabiles Rust-API; die
Implementierung darf wechseln, der Vertrag nicht.

## Übersicht

```
kernel_main
  ├─ arch::*            Systemregister, Timer, Exceptions
  ├─ mmu::init()        Page-Tables
  ├─ heap::init()       globaler Allokator
  ├─ drivers::uart      PL011 (println!)
  ├─ drivers::ramfb     Framebuffer erzeugen
  ├─ gfx_demo           Demo zeichnen (rkos-gfx)
  ├─ package_view(BootInfo)            /apps/*.elf aus system.rkos
  ├─ desktop::run(fb, ShellContext, keyboard, package)
  │    ├─ rkos_de::Desktop  (WM + Taskbar + Startmenü)
  │    ├─ rkos_compositor::Compositor  (Backbuffer + Zeilen-Diff)
  │    ├─ appfs / rkos_modloader::LoadedApp  (ELF-Apps aus /bin)
  │    ├─ rkos_app_terminal::TerminalApp     (Fallback einkompiliert)
  │    ├─ drivers::virtio_input  Tastatur
  │    └─ drivers::ramfb::flush_range  Cache-Clean (Dirty-Rect)
  └─ run_shell()         Fallback: rkos_terminal::Session über UART
```

## 1. `rkos-terminal`: Text-Ein-/Ausgabe

```rust
pub trait TextIo {
    fn write(&mut self, bytes: &[u8]);
    fn poll_key(&mut self) -> Option<Key>;
    fn read_key(&mut self) -> Option<Key>;   // blockierend, Default: poll-Schleife
    fn uptime_ms(&self) -> u64 { 0 }         // optional
}

// Read-only Sicht auf das Initramfs (Shell: ls/cat/cd), siehe `rofs.rs`.
pub trait ReadOnlyFs: Send + Sync {
    fn is_dir(&self, path: &str) -> bool;
    fn list(&self, dir: &str) -> Vec<String>;
    fn read<'a>(&'a self, path: &str) -> Option<&'a [u8]>;
    fn size(&self, path: &str) -> Option<u64>;
}

pub enum Key { Char(char), Enter, Backspace, Tab, Escape, Up, Down,
               Left, Right, Home, End, PageUp, PageDown, Delete,
               Interrupt, CtrlL, CtrlD,
               F(u8),          // Funktionstasten als Key::F(1) .. Key::F(12)
               Unknown }
```

`PageUp`/`PageDown` sind seitenweise: die vfs-TTY-Zeilendisziplin bewegt den
Eingabe-Cursor um eine Bildschirmseite (`winsize` cols x rows), das
Desktop-Terminal blaettert seitenweise durch den Scrollback (jede andere Taste
springt zurueck zur Live-Ansicht), Nano verschiebt den Dokument-Cursor um eine
Textseite. Apps erhalten die Tasten ueber die ABI-Tags 16/17.

**Implementierungen (Kernel):**

| Typ | Datei | Quelle/Senke |
|---|---|---|
| `KernelUartIo` | `kernel/console.rs` | PL011 TX/RX |
| `DualIo` | `kernel/console_dual.rs` | UART + fbcon, UART + virtio-keyboard |
| `GridIo` (intern) | `crates/apps/terminal/src/lib.rs` | Zeichen-Grid im Fenster |

**Shell-API** (von Kernel, Bootloader und TerminalApp genutzt):

```rust
ShellContext { fs: ShellFs,                     // RamFs oder VFS-Fassade
               package: Option<&'static rkos_pkg::Pkg<'static>>, // /system, /apps, /etc, ...
               mounts: &'static [Mount],                     // /disk (rw)
               cwd: String, boot_ts_ms: u64, cmdline: String,
               version: &'static str, reboot: Option<fn() -> Result<(), RebootError>>,
               now: Option<fn() -> DateInfo>, sysinfo: SysInfo,
               // Uhr/Zeitzone (Kernel: clock::now_epoch/uptime_ms, Config)
               now_epoch: fn() -> u64,        // 0 = keine RTC
               uptime_ms: fn() -> u64,        // 0 = TextIo::uptime_ms()
               utc_offset_minutes: i32, tz_label: &'static str,
               clock_24h: bool,
               // PATH + Prozess-API fuer automatische Tools
               search_paths: &'static [&'static str],   // Default ["/apps"]
               exec: Option<&'static dyn Exec>,
               kmsg: Option<&'static dyn log::Kmsg> }   // /dev/kmsg fuer rklog
Shell::new(ctx) / init() / execute_line(io, line) / render_prompt(io)
fetch::render(io, &ctx)   // Boot-Übersicht
```

**Uhr und Zeitzone** (`crates/terminal/src/clock.rs`): Der Kernel setzt
`now_epoch` aus `clock::now_epoch()` (Sekunden seit Unix-Epoch, 0 = keine RTC)
und `uptime_ms` aus `clock::uptime_ms()`; `utc_offset_minutes`, `tz_label` und
`clock_24h` kommen aus `rkos-config` (`utc_offset_minutes`, `timezone_label`,
`clock_24h`). `tz_label` darf leer bleiben, dann leitet die Shell ein Label aus
dem Offset ab (`UTC`, `CET`, `CEST`; andere Offsets ohne Label). Die
Formatierung ist rein funktional und host-testbar:

```rust
clock::format_date(epoch, offset_minutes, clock_24h, label) -> String
// "Mo 3. Dez 2026, 20:15:42 CET (UTC+01:00)" / "8:15:42 PM"
clock::format_uptime(ms) -> String     // "up 5m 12s"
clock::format_hms(ms) -> String        // "00:05:12"  (no-RTC-Fall)
clock::format_zone(offset, label) -> String
clock::parse_offset("+02:00") -> Option<i32>       // -12:00..=+14:00
clock::date_info_to_epoch(&DateInfo) -> u64         // Legacy-Fallback
```

Kommandos: `date` (bei `now_epoch() == 0`: `keine RTC, Uptime HH:MM:SS`),
`uptime` (`up 5m 12s`) und `tz [±HH:MM|UTC|CET|CEST]`. `tz` ohne Argument zeigt
`Zone, Offset, 24h/12h`; `tz +02:00` setzt den Offset **nur fuer die Sitzung**
und leert `tz_label` (Label wird neu abgeleitet), mit Hinweis auf
`/disk/rkos/settings.conf`.

Der Kernel mountet das RKPK-Paket ueber `rkos_vfs::PkgFs` und setzt `context.package` sowohl fuer die UART-/fbcon-Shell als
auch fuer die einkompilierte Desktop-Terminal-App. Das geladene
`terminal.elf` erhaelt die Archivbytes ueber den ABI-v2-`set_data`-Hook und
baut dieselbe Sicht lokal auf. Schreibversuche auf Initramfs-Pfade lehnt die
Shell mit `read-only filesystem` ab; RamFs bleibt fuer `/home`, `/tmp` usw.
zustaendig.

**Mounts (rw):** `ShellContext.mounts: &'static [Mount]` ergaenzt die Sicht um
plattformseitig gemountete, schreibbare Dateisysteme. Der Kernel stellt
`disk::mounts()` fuer `/disk` (FAT32 auf dem zweiten virtio-blk) bereit:

```text
Lookup-Reihenfolge: Mounts (laengster Prefix) -> Initramfs (ro) -> RamFS (rw)
Pfade an MountFs: absolut inkl. Prefix, z. B. "/disk/hello.txt"
```

`DiskMount` (ZST in `kernel/src/disk.rs`) leitet `is_dir/list/read/size/write/
mkdir/remove` an den gemounteten `rkos_vfs::Vfs` weiter; Fehler werden auf
`MountError` abgebildet. Die UART-/fbcon-Shell und der einkompilierte
Terminal-Fallback bekommen die Tabelle direkt. Das geladene `terminal.elf`
erhaelt sie ueber den ABI-v2-`set_data`-Payload (`RKOSMNT1`): 40 Bytes mit
Initramfs-Zeiger/-Laenge und `Mount`-Tabellenzeiger/-Laenge; die App uebernimmt
beide als `'static`, weil Kernel-Initramfs und Mount-Tabelle fuer den ganzen
Boot leben. Ohne `/disk` ist die Tabelle leer und `/disk` faellt auf
"nicht gefunden" zurueck.

**Schreibbare Mounts (z. B. `/disk`)**: zusaetzlich zu `ReadOnlyFs` gibt es
`MountFs` fuer persistente, blockgeraet-basierte Dateisysteme. Der Kernel
implementiert es als zustandslosen `DiskMount` (`disk.rs`, intern
`disk::with_vfs`) und legt eine statische Mount-Tabelle an:

```rust
pub trait MountFs: Send + Sync {
    fn is_dir(&self, path: &str) -> bool;
    fn list(&self, dir: &str) -> Vec<String>;
    fn read(&self, path: &str) -> Option<Vec<u8>>;   // owned, Blockgeraet
    fn size(&self, path: &str) -> Option<u64>;
    fn write(&self, path: &str, data: &[u8]) -> Result<(), MountError>;
    fn mkdir(&self, path: &str) -> Result<(), MountError>;
    fn remove(&self, path: &str) -> Result<(), MountError>;
}

pub struct Mount { pub prefix: &'static str, pub fs: &'static dyn MountFs }
// Kernel: static MOUNTS: [Mount; 1] = [Mount { prefix: "/disk", fs: &DiskMount }];
//         context.mounts = &MOUNTS;   (bzw. disk::mounts())
```

Pfade kommen absolut **inklusive Prefix** an (`/disk/report.txt`). `remove`
loescht Dateien und Verzeichnisse (Verzeichnisse rekursiv; die Shell ruft es fuer
Verzeichnisse nur mit `rm -r` auf). `MountError::as_str()` liefert dieselben
deutschen ASCII-Texte wie `FsError` (`nicht gefunden`, `kein Platz`, ...).

**Dateisystem-Reihenfolge der Shell** (fuer alle Pfad-Kommandos):

1. **Mounts** (`mounts`) — laengster passender Prefix gewinnt; `/disk` shadowt
   alles darunter, auch gleichnamige RamFs-Eintraege.
2. **System-Paket** (`package`, read-only) — `/system`, `/apps`, `/etc`, ...
3. **RamFs** (`fs`, schreibbar) — `/home`, `/tmp`, ...

`ls /` vereinigt die Eintraege aller drei Schichten, Mount-Punkte erscheinen als
Verzeichnisse (`disk/`). `write`/`touch`/`mkdir`/`rm` routen in die erste
passende Schicht; auf Initramfs-Pfade antworten sie mit `read-only filesystem`.
`mv` ueber eine Mount-Grenze wird mit `auf Mounts nicht unterstuetzt` abgelehnt.

## 1a. Automatische Tool-Erkennung (PATH)

ELF-Programme werden ohne statische Liste zu Shell-Kommandos. Vertrag:

```rust
pub const DEFAULT_SEARCH_PATHS: &[&str] = &["/apps"];

pub trait Exec: Sync {
    /// Startet `path` mit `args` (execve); Rueckgabe = Exit-Code.
    fn run(&self, path: &str, args: &[&str]) -> i32;
}

pub struct Tool { pub name: String, pub path: String, pub label: String }
pub fn tools::discover(ctx) -> Vec<Tool>   // scannt search_paths, filtert ELF-Magic
pub fn tools::find(ctx, name) -> Option<Tool> // name, dann name.elf
pub fn tools::list_dir(ctx, dir) -> Vec<Entry>  // Mounts -> Initramfs -> RamFs
pub fn tools::complete_entries(ctx, token, dirs_only) -> Vec<String>
pub fn tools::is_elf_file(ctx, path) -> bool
```

- **PATH = nur `/apps`** (`ShellContext::search_paths`). `/system` und
  `/disk/apps` sind **nicht** automatisch; dortige ELFs starten nur ueber
  `run /pfad/elf` (oder spaeter den Desktop). Aenderbar pro Plattform.
- Aufloesung `foo`: eingebaute Kommandos (`COMMANDS`, `cd`) **zuerst**, dann
  `/apps/foo`, dann `/apps/foo.elf`. Kein Treffer -> `foo: command not found
  (help)`. Ein ELF ohne `.elf`-Endung wird trotzdem gefunden (Magic-Filter,
  nicht Dateiname).
- Start: `Exec::run` aus `ShellContext::exec`; fehlt der Hook, meldet die Shell
  `exec: Prozess-API nicht verfuegbar`. Nicht-Null-Exitcode wird als
  `name: exit code N` ausgegeben.
- Kommandos: `tools` (nur PATH-Programme mit Pfad), `which` (Pfad oder
  `shell builtin`), `type` (Builtin/extern inkl. Konflikt-Hinweis),
  `run PATH [ARGS...]` (beliebige Pfade, ELF-Pruefung, Verzeichnis/Textdatei
  wird abgelehnt).
- **Tab-Completion**: `Shell::complete_at(line, token, first)` liefert
  Kommando-/Tool-Namen fuer das erste Wort, Pfade fuer `cat`/`run` und nur
  Verzeichnisse fuer `cd`; `LineEditor::read_line_with(io, provider)` bindet
  das an den Editor (die UART-/Bootloader-Shell nutzt es ueber `Session::run`).
  Die DE-Terminal-App hat einen eigenen Eingabepuffer; ihr Tab-Handler muss
  denselben Provider anbinden (Wright/Hermes).
- Mehrere `search_paths` sind erlaubt; bei Namenskonflikten gewinnt der erste
  Pfad, innerhalb eines Pfades `foo` vor `foo.elf`.

## 1d. Kernel-Log: `rklog` + `/dev/kmsg`

`crates/terminal/src/log.rs` stellt den Userspace-Log-Viewer bereit; der
Kernel liefert nur das Geraet (Vertrag: `docs/LOGGING.md`).

```rust
pub trait Kmsg: Sync {
    fn read_record(&self) -> Option<Vec<u8>>; // naechste Textzeile am Cursor
    fn has_more(&self) -> bool;               // poll(POLLIN), ggf. blockierend
    fn clear(&self) -> bool;                  // ioctl(RKIO_LOG_CLEAR)
}
ShellContext { kmsg: Option<&'static dyn Kmsg> }  // Default None

// Record-Zeile: "<epoch_ms> <level> <subsystem> <message>"
log::parse_record(&str) -> Option<LogRecord>
log::Options::parse / matches / format_plain / format_json
log::append_log(ctx, path, bytes, limit) -> SaveInfo   // Rotation nach .1
log::cmd_rklog(io, ctx, args)                          // rklog/logs/dmesg
```

Kommandos `rklog`, `logs`, `dmesg` (Aliase; Builtin-Vorrang): `-f`, `-n N`,
`--since HH:MM`, `--boot`, `-l debug|info|warn|error`, `-s SYS`, `-g PAT`,
`--json`, `-c`, `--save PATH`. Fehlt `kmsg`, meldet das Kommando
`/dev/kmsg nicht verfuegbar`; Host-Tests in `crates/terminal/tests/rklog.rs`
decken Parser, Filter, Follow, JSON und Rotation mit einem Mock-Geraet ab.

## 1c. Prozess-Terminal: `SurfaceIo` + VFS-Fassade

`crates/terminal` laeuft im Userland-Prozess unveraendert weiter; zwei
Fassaden ersetzen Kernel-nahe Teile:

```rust
// Feature "surface" (nur Prozess-Builds; Kernel/Bootloader bleiben dep-frei)
pub struct SurfaceIo { .. }                     // implementiert TextIo
impl SurfaceIo {
    pub fn new(cols: usize, rows: usize) -> Self;
    pub fn push_event(&mut self, event: &rkos_surface_client::Event);
    pub fn push_key(&mut self, key: Key);
    pub fn render(&mut self, buffer: &mut SurfaceBuffer, style: &SurfaceStyle);
    pub fn visible_text / grid_text / cursor / scroll / page_up / page_down;
}
pub fn surface::key_from_linux(code: u16, mods: u8) -> Option<Key>;

// Immer verfuegbar
pub trait Vfs: Sync {                            // Syscall-Fassade
    fn exists/is_dir/is_file(..);
    fn list(&self, dir: &str) -> Vec<DirEntry>;
    fn read(&self, path: &str) -> Option<Vec<u8>>;
    fn size/write/touch/mkdir/remove/rename(..);
    fn entries/files/dirs/used_bytes() -> ..;    // mem-Statistik
}
pub enum ShellFs { Ram(RamFs), Vfs(&'static dyn Vfs) }
impl ShellContext {
    pub fn new_process(vfs: &'static dyn Vfs) -> Self; // fs=Vfs, initramfs=None, mounts=&[]
}
```

Alle Shell-Kommandos (`ls`, `cat`, `write`, `mkdir`, `rm`, `cd`, `tools`,
`run`, …) laufen unveraendert ueber `ctx.fs`; im Prozess ist das die
VFS-Fassade (`openat`/`read`/`write`/`getdents64`), im Kernel/Bootloader das
RAMFS. `ShellContext::new_process` deaktiviert Initramfs-/Mount-Overlay, weil
der VFS-Baum `/apps`, `/disk`, `/etc` bereits vereinigt.

**Stand:** `/apps/terminal.elf` (`crates/apps/terminal-shell`) nutzt bereits
`ShellContext::new_process(&ProcessVfs)`, zeichnet aber ueber
`TerminalApp::draw` in einen `SurfaceBuffer` (apps/terminal-Grid, kein
`SurfaceIo`). `ProcessVfs` implementiert `Vfs` mit `stat`/`open`/`read`/
`write`/`getdents64`; Tasten kommen als `Event::Key` und werden mit
`key_from_code` uebersetzt (Surface-Protokoll: `0x8000 | ASCII` fuer Text,
Linux-Codes fuer Sondertasten, `0x8003/0x800c/0x800d` fuer Ctrl+C/L/D).
`SurfaceIo` ist die Alternative fuer den `TextIo`/`LineEditor`-Pfad und
host-getestet; sie ist im aktuellen Terminal-Prozess noch nicht verdrahtet.
`exec` und `reboot` sind im Terminal-Prozess gesetzt (`ProcessExec` bzw.
`reboot(2)` mit `LINUX_REBOOT_CMD_RESTART`); `now_epoch`/`uptime_ms` und
`kmsg` folgen. Schlaegt `reboot(2)` fehl, liefert der Hook
`RebootError` (`ENOSYS`/`EPERM`/sonstiger Errno) und die Shell meldet
`reboot: …` statt eines stillen Fehlschlags.

Zwei moegliche Prozess-Schleifen:

```rust
// A) aktueller Terminal-Prozess (TerminalApp-Grid + SurfaceBuffer)
let mut ctx = ShellContext::new_process(&VFS);   // statische Syscall-Fassade
ctx.exec = Some(&EXEC);                          // fork/execve (folgt)
ctx.now_epoch = clock::now_epoch;                // clock_gettime (folgt)
ctx.uptime_ms = clock::uptime_ms;
let mut app = TerminalApp::new(ctx);
loop {
    let ev = client.poll_event()?.unwrap();
    if let Event::Key { code, mods, .. } = ev { app.key(key_from_code(code, mods)); }
    if let Ok(mut buf) = client.buffer() {
        if let Some(mut fb) = buf.framebuffer() {
            app.draw(&mut fb, rect, &palette);
            client.damage(...); client.commit();
        }
    }
}

// B) TextIo/LineEditor-Pfad (SurfaceIo, u. a. fuer Tab-Completion)
let mut ctx = ShellContext::new_process(&VFS);
let mut shell = Shell::new(ctx); shell.init();
let mut io = SurfaceIo::new(cols, rows);
// pro Frame: io.push_event(&event); io.render(&mut surface_buffer, &style);
// bei Enter: shell.execute_line(&mut io, &line);
```

`key_from_linux` akzeptiert beide Kodierungen (`0x8000 | char` und rohe
Linux-Codes); `MOD_CTRL = 4` entspricht der aktuellen `de.elf`-Konvention.

Unterschiede zum App-ABI-Weg: keine `&'static`-Kernel-Referenzen (VFS/Exec
sind Prozess-globale Objekte), kein `App::draw`/`key`-Callback, keine
`RKOSMNT1`-Payloads. `Session::run`/`LineEditor` bleiben nutzbar, blockieren
aber im `poll_key`; ein Surface-Prozess treibt `Shell` deshalb direkt und nutzt
`Shell::complete_at` fuer Tab-Vervollstaendigung, oder fuellt `SurfaceIo` aus
dem Surface-Client.

## 1b. Kernel-API heute, Userland-Syscall morgen

`docs/STRUCTURE.md` legt fest: der Kernel bootet und stellt Ressourcen bereit,
alles Sichtbare ist Userland. `rkos-terminal` ist deshalb **gemeinsame
Vertrags-/Parser-Bibliothek** (`no_std` + `alloc`, seit dem Layering-Gate ohne
jede Crate-Abhaengigkeit): Key-Typen, Shell-Parser, Line-Editor, Formatierung,
Mount-/ReadOnlyFs-Typen, Screen-/Dokument-Logik. Kein `arch`, kein `mm`, kein
direkter Framebuffer, keine MMIO-Zugriffe. `PgUp`/`PgDn` sind reine
Puffer-/Cursor-Logik (vfs-TTY, Terminal-Scrollback, Nano-Dokument) und
funktionieren unveraendert in einem EL0-Prozess.

| Heute (Kernel-API, Phase A/B) | Ziel (Userland-Prozess, Phase C/D) |
|---|---|
| `rkos_de::app::App::draw(fb, rect, palette)` mit `rkos_gfx::Framebuffer` | `/dev/fb0` per `mmap`; `rkos_gfx::Framebuffer` bleibt als Userland-View auf den gemappten Speicher |
| `rkos_de::app::App::key(Key)` (Kernel ruft `AppVTable::key`) | `/dev/input0` (evdev-artige Key-/Pointer-Events, `read`) |
| `AppVTableV2::set_data` mit `RKOSMNT1`-Payload (Initramfs + `Mount`-Tabelle) | entfaellt: `/` ist das gemountete VFS; Dateien ueber `open/read/write/ioctl`, Mounts im VFS |
| `ShellContext::package` / `ShellContext::mounts` / `RamFs` | VFS-Syscalls; die Shell liest Pfade ueber `openat/read/getdents` |
| `ShellContext::reboot/now/now_epoch/uptime_ms` (Fn-Pointer) | `reboot(2)`, `clock_gettime(2)`, Uptime aus `/proc`/vDSO |
| `modloader` laedt ELF in den Kernel-Adressraum | Kernel startet `/system/start`, Apps via `fork/execve`; `app-abi` wird Syscall-ABI |
| `TextIo` der Bootloader-/UART-Shell | bleibt als Kernel-Konsole fuer Boot/Notausgang erhalten |

Die App-Traits (`rkos_de::app::App`, `KeyOutcome`, `Canvas`) sind
**Uebergangs-API**. In der Zielarchitektur ersetzt jeder App-Prozess den
`draw`-Callback durch eine eigene Event-Loop (Framebuffer-View + `read` auf
`/dev/input0`); die App-eigene Logik (Shell, Grid, Dokument, Keymap) bleibt
davon unberuehrt. Siehe `docs/APPS.md` fuer die Aufteilung pro App.

## 1c. Linux-ABI: Geräte, Shared Memory und IPC

Verbindlich ist `docs/STRUCTURE.md` Abschnitt 2b. Das native Geräte-ABI liegt
in `crates/abi` (`rkos-abi`: `RkFbInfo`, `RkFbMode`, `RKIO_FB_*`); die
Linux-Kompatibilität (`ioctl`, `mmap`, `poll`, `socket`) in `crates/linux-abi`,
die Input-Records in `rkos_hid::wire`.

```rust
// /dev/fb0 (nur DE/`/system/start` erhält Schreibzugriff)
FbInfo { width: u32, height: u32, stride_px: u32, format: u32, addr: u64 } // 24 B
FbMode { width: u32, height: u32 }                                        // 8 B
RKIO_FB_INFO=0x524b1001, RKIO_FB_MODE_GET=0x524b1002, RKIO_FB_MODE_SET=0x524b1003, RKIO_FB_FLUSH=0x524b1004
mmap(NULL, stride_px*height*4, PROT_READ|PROT_WRITE, MAP_SHARED, fd, 0)

// /dev/input0: 8-Byte-Records, exakt rkos_hid::wire
kind u8 | flags u8 | code u16 | value u32
// kind: 1 KEY, 2 MOVE(abs), 3 BUTTON, 4 WHEEL; flags.bit0 = pressed/abs

// Shared Memory / IPC (Syscall-Nummern)
memfd_create=279, ftruncate=46, mmap=222, munmap=215
socket=198, socketpair=199, bind=200, listen=201, accept=202, connect=203
sendmsg=211, recvmsg=212, ppoll=73, pselect6=72   // kein poll(2) auf arm64
getdents64=61, openat=56, close=57
clone=220, execve=221, wait4=260
```

`FileTable` in `crates/linux-abi/src/traits.rs` ist die Naht: `memfd_create`,
`ftruncate`, `mmap(fd, offset) -> MmapInfo`, `socketpair`, `bind`, `listen`,
`accept`, `connect`, `sendmsg`, `recvmsg`; das VFS implementiert sie, der Runner
mappt `MmapInfo` in den Prozess und schreibt `SCM_RIGHTS`-FDs zurück. Der Kernel
enthält **keine** Surface-/Fensterlogik.

## 2. `rkos-gfx`: Zeichnen

```rust
Framebuffer {                      // View auf RAM oder ramfb, 32bpp oder RGB565
    unsafe fn new(ptr, width, height, stride_px, format) -> Option<Self>;
    fn clear(color) / fill_rect(x, y, w, h, color);
    fn set_pixel(x, y, color) -> bool / get_pixel(x, y) -> Option<Color>;
    fn draw_line(x0, y0, x1, y1, color) / draw_circle(cx, cy, r, color);
    fn blit(dst_x, dst_y, src_w, src_h, data, src_format) -> bool;
    fn draw_bitmap(x, y, w, h, data, BitmapFormat) -> bool;
    fn draw_char(x, y, ch, color) -> i32;
    fn draw_text(x, y, text, color) -> i32;
    fn draw_text_scaled(x, y, text, color, scale, bg);
    fn text_width(text, scale) -> i32;
    fn scroll_up(pixels, fill) / scroll_up_lines(lines, fill);
}
Color::rgb / rgba / hex / blend_over
PixelFormat::{Rgb32, Bgr32, Rgb565}
BitmapFormat::{Rgb565, Rgba8888}
```

Alle Zeichenoperationen **clippen** an den Rändern und panicken nie. Der Kernel reicht
den ramfb-Puffer als `Framebuffer` an den Compositor weiter (`unsafe Framebuffer::new`);
das DE zeichnet in dessen Backbuffer. Ohne Compositor (Heap-OOM-Fallback) zeichnet das
DE direkt auf den ramfb-Puffer; die Terminal-App zeichnet immer nur über `Framebuffer`.

## 2a. `rkos-compositor`: Backbuffer + Dirty-Rects

```rust
Compositor::new(width, height) -> Option<Self>   // Vec<u32>-Backbuffer (Rgb32, stride = width)
compositor.width() / height() / backbuffer_bytes()
compositor.framebuffer() -> Framebuffer          // Zeichen-View auf den Backbuffer
compositor.present(&mut real) -> Rect            // Zeilen-Diff, kopiert nur geänderte Spans
compositor.present_full(&mut real) -> Rect       // erster Frame / Moduswechsel
compositor.present_rect(&mut real, rect) -> Rect // bekannter Bereich, ohne Diff
compositor.take_dirty() -> Rect                  // Bounding-Box des letzten present, danach leer
compositor.dirty_after_last_present() / last_present_bytes() / bytes_copied() / frames()
Rect { x, y, w, h } // new/empty/is_empty/right/bottom/area/contains/union/intersection
```

- Der Backbuffer ist ein gepacktes `Rgb32`-Feld (`stride = width`); das DE
  zeichnet ausschließlich über `Compositor::framebuffer()`.
- `present` vergleicht zeilenweise Backbuffer und echtes `Framebuffer` und
  kopiert nur geänderte Pixel-Spans. Das Ziel muss `PixelFormat::Rgb32` sein;
  ein kleineres Ziel wird an `width`/`height` beschnitten, `stride_px` wird
  korrekt berücksichtigt. Die Kopie berührt nur die gemeldete Bounding-Box.
- `take_dirty` liefert die Bounding-Box aller kopierten Spans (nicht einzelne
  Rects) und setzt sie zurück. Der Kernel ruft danach
  `ramfb::flush_range(fb, rect.x, rect.y, rect.w, rect.h)` auf; ein leeres
  `Rect` überspringt den Flush.
- Der Compositor macht **keine** Cache-Pflege und keinen MMIO-Zugriff.
  `framebuffer()` liefert einen `Framebuffer` mit Rohzeiger (keine
  Lifetime-Bindung); er muss vor dem nächsten `present` und vor dem Drop des
  Compositors gedroppt werden — der Kernel scoped ihn.

## 2b. `rkos-audio`: Mixer + System-Sounds

```rust
Audio::new()
set_volume(u8) / volume() -> u8
play(Sound) -> bool                  // Boot, Click, Error, Notify, Ok
play_tone(freq_hz: u16, ms: u16) -> bool
active() -> bool
mix_into(&mut [i16])                 // 48 kHz stereo, interleaved, clamped
```

`Sound` ist eine feste Frequenzfolge (`Sound::tones()`), die der Mixer in eine
der vier Stimmen laedt. Das Crate ist `no_std` (Host-Tests mit `cargo test` in
`crates/audio`). Der Kernel kombiniert es in `sound.rs` mit `VirtioSnd`.

## 2c. `rkos-clock`: RTC + Uptime

```rust
clock::init()                         // PL031-Snapshot + CNTPCT-Basis (einmal)
clock::has_rtc() -> bool
clock::now_epoch() -> u64             // RTC + Delta, ohne RTC Sekunden seit Boot
clock::uptime_ms() -> u64
clock::local_time(offset_min: i32) -> (u8, u8, u8, u32)   // h, m, s, Tag
clock::local_date(offset_min: i32) -> (i32, u32, u32)     // Jahr, Monat, Tag
clock::format_hm(offset_min: i32, clock_24h: bool) -> String
clock::date_info() -> DateInfo        // fuer ShellContext::now
```

`Pl031::init()/read_epoch()/set_epoch()` liegt in `rkos-drivers`; ohne RTC
liefert `clock` nur die Uptime. `date`/`uptime` bauen auf diesen Funktionen auf.

## 2d. `rkos-pci`: PCIe/xHCI (Stufe 1)

```rust
rkos_pci::scan() -> Vec<PciDevice>
rkos_pci::scan_at(ecam_base: u64) -> Vec<PciDevice>
PciDevice::is_xhci() / is_qemu_xhci() / xhci_name()
PciDevice::size_mmio_bar(index) -> u64
PciDevice::assign_mmio_bar(index, address) -> bool
PciDevice::enable_memory() / enable_bus_master()
```

ECAM-Basen: `0x4010_0000_00` (QEMU >= 5) und `0x3F00_0000` (Legacy); die MMU
mappt beide. `usb::probe()` (Kernel, Feature `usb-selftest`) loggt die xHCI-
Funktion und ihre Capability-Register. HID/Command-Ring folgen in Stufe 2/3.

## 3. `rkos-de`: Desktop

```rust
// app.rs
Rect { x, y, w, h } mit new/right/bottom/contains/inset/clip
Canvas<'a>  // relativ zum Client-Rect, mit fill/clear/text/border
trait App {
    fn title(&self) -> &str;
    fn preferred_size(&self) -> (i32, i32);
    fn draw(&mut self, fb: &mut Framebuffer, rect: Rect, palette: &Palette);
    fn key(&mut self, key: Key) -> KeyOutcome;   // Handled | Ignored | Close
    fn resize(&mut self, width: i32, height: i32);
}

// wm.rs
Desktop::new()
Desktop::open_boxed(Box<dyn App>) -> WindowId
Desktop::maximize(id) / focus(id) / raise(id) / close_window(id)
Desktop::handle_key(Key) -> bool     // true = neu zeichnen
Desktop::render(&mut Framebuffer)    // kompletter Frame
Desktop::set_clock(&str) -> bool     // Taskbar-Uhr, fester Puffer
Desktop::clock() -> &str / set_clock_visible(bool)
Desktop::set_theme_name(&str, Option<u32>) -> bool   // z.B. ("orchis-light", Some(0xRRGGBB))
Desktop::set_screen_size(w, h)

// Startmenü (Taskbar links; der Kernel besitzt die App-Registry):
struct Launcher { id: u8, label: &'static str, rect: Rect }   // rect = Menüzeile
Desktop::set_launchers(&[(u8, &'static str)])  // installiert und layoutet sofort neu
Desktop::launchers() -> &[Launcher]
Desktop::start_menu_open() / start_menu_index() / start_menu_rect()
Desktop::open_start_menu() / close_start_menu() / toggle_start_menu()
Desktop::take_launch() -> Option<u8>           // Auswahl, einmalig abholen

// Pointer (render() bleibt zeigerfrei und deterministisch):
Desktop::set_cursor(x, y)                  // nur Position, keine Gesten
Desktop::pointer_move_to(x, y)             // ABSOLUT (Tablet/USB) + Drag/Resize/Hover
Desktop::pointer_move(dx, dy)              // RELATIV (Maus) + Drag/Resize/Hover
Desktop::pointer_button(left, pressed, now_ms)
Desktop::render_with_cursor(&mut Framebuffer)  // + Hover, Zeiger, Klick-Ring
```

**Startmenü**: Das `rkos`-Logo links in der Taskbar (oder `F12`) öffnet ein Panel
über der Taskbar mit einem Eintrag pro Launcher (`>_` Terminal, `i` Sysinfo,
`/` Dateien, `GB` GameBoy, Zahnrad Einstellungen, Stift Editor). Pfeil hoch/runter wählt, `Enter` startet, `Esc` oder
ein Klick außerhalb schließt; Maus-Hover hebt die Zeile hervor und setzt die
Auswahl. Solange das Menü offen ist, gehen Pfeile/`Enter`/`Esc` **nicht** an die
fokussierte App. Eine Auswahl setzt nur `pending_launch`; der Kernel ruft
`take_launch()` in seiner Loop auf und öffnet die App (bevorzugt aus dem
Initramfs, sonst die einkompilierte Variante). Die Taskbar enthält keine
App-Buttons mehr: nur Logo, Fenster-Buttons, Uhr und `[F1] Hilfe`.

Vom Kernel belegte IDs: **1 = Terminal**, **2 = Sysinfo**, **3 = Dateien**,
**4 = GameBoy**, **5 = Einstellungen**, **6 = Editor**. Global wirken
**F5**/`Strg+R` (Userland-Restart) und **F9** (FPS/Profiler-Overlay);
**F12** oeffnet/schliesst das Startmenue. F2–F8 sind Legacy aus der
Kernel-Aera und im Userland-DE nicht verdrahtet (Apps starten ueber das Menue
oder `run`).

**Look (Orchis-inspiriert, Material Design)**: `theme.rs` liefert drei Paletten
und setzt sie global zur Laufzeit (siehe „Theme" unten):

Alle Paletten liegen in `rkos-theme` (`crates/theme`):

* `Palette::orchis_dark()` — Default (`DEFAULT_THEME`): Indigo-Akzent `#7c6cf5`
  (Hover `#8f82ff`), Flächen `#1a1b1e` / `#212227` / `#26272c`,
  Text `#e6e6e9` / `#a6a8b0`, Sekundär `#4f9cf9`, Erfolg `#4caf50`,
  Warn `#ffb74d`, Fehler `#ef5350`.
* `Palette::classic()` — der bisherige rkos-Look (dunkelblau, grün).
* `Palette::orchis_light()` — helle Variante: Flächen `#f5f5f7` / `#ffffff` /
  `#ececf0`, Text `#1c1c1e` / `#5c5c66`, gleicher Akzent.

Chrome: Fenster mit Radius 10 und 1px-Kontur, Titelleiste 24px mit Gradient,
zentriertem Titel und runden `–`/`□`/`×`-Buttons (Hover rot beim Schließen),
2px-Akzentlinie unter der Titelleiste als Fokusmarke, 3-stufige
Elevation-Schatten, Taskbar mit Gradient + Akzentkante, runde Fenster-Buttons
mit Akzent-Unterstrich, `[F1] Hilfe` als Pill, Startmenü-Panel mit Radius 12,
Kopfzeile `rkos`, 16×16-Icon-Kacheln und Fade-in über `now_ms`.

Das Aussehen ist von **Orchis** und **Material Design** *inspiriert*; es ist
kein Orchis-CSS, kein Asset und kein GPL-Code übernommen (Orchis ist GPL-3.0,
rkos bleibt MIT).

**Theme (eigenes Crate `rkos-theme`, global zur Laufzeit)**: Die Paletten
gehören **nicht** dem Kernel und nicht dem DE, sondern `crates/theme`
(`rkos-theme`, `no_std`, ohne DE-/Kernel-Abhängigkeit, linkbar auch in Apps).
`rkos-de` re-exportiert das Crate als `rkos_de::theme`:

```rust
// rkos-config: EINE ThemeName-Enum, ein Serialisierungsformat, ein Label
pub enum ThemeName { OrchisDark, Classic, OrchisLight }
impl ThemeName {
    pub const ALL: [ThemeName; 3];
    pub const fn as_str(self) -> &'static str;    // "orchis-dark", ...
    pub const fn label(self) -> &'static str;     // "Orchis Dark", ...
    pub fn parse(text: &str) -> Option<ThemeName>; // case-insensitiv, -/_ ignoriert
}

// rkos-theme (re-exportiert `ThemeName`, kennt die Paletten)
pub use rkos_config::ThemeName;
pub struct Palette { /* ~19 Tokens + Helfer, siehe unten */ }
pub struct Theme { pub palette: Palette, pub radius: u8, pub accent: Rgb }
pub const fn palette_for(name: ThemeName) -> Palette;
impl Theme {
    pub fn from_name(name: &str, accent: Option<u32>, radius: u8) -> Theme;
}
pub fn set_theme(theme: Theme);       // atomar, jederzeit (auch nach dem Boot)
pub fn current() -> Theme;            // der Renderer liest das Theme nur hier
pub fn global_generation() -> u64;    // steigt bei einer echten Änderung

// rkos-de
impl Desktop {
    fn set_theme(&mut self, theme: Theme) -> bool;   // global + Palette, true = geändert
    fn set_theme_name(&mut self, name: &str, accent: Option<u32>) -> bool;
    fn theme_generation(&self) -> u64;               // für die Kernel-Redraw-Logik
}
```

Der Kernel **transportiert nur Strings/Zahlen** aus seiner Config
(`rkos-config`: `theme=orchis-dark|classic|orchis-light`, `accent=#rrggbb`) und
ruft `Desktop::set_theme_name(name, accent)` bzw. `theme::set_theme`. Er kennt
keine `Palette`, kein `Rgb` und keine Token-Namen. `Theme::accent` überschreibt
`palette.accent` und leitet `accent_hover` (12 % heller) ab; `radius` steuert
Fensterradius (Panels +2, Taskbar-Buttons −2). Die Settings-App nutzt
`ThemeName::ALL`/`label()` (aus `rkos-config`, re-exportiert über
`rkos_theme`/`rkos_de::theme`) für ihre Auswahl. Gespeichert wird ein Seqlock
über Atomics: keine Allokation, Leser blockieren nie, Writer werden serialisiert.

Abhängigkeiten (keine Zyklen): `rkos-config` → nichts; `rkos-theme` →
`rkos-config`, `rkos-gfx`; `rkos-de` → `rkos-theme`, `rkos-gfx`,
`rkos-terminal`.

**Fenster per Maus vergrößern/verkleinern**: Jedes Fenster hat drei
Resize-Griffe — rechte Kante (Breite), untere Kante (Höhe) und rechte untere
Ecke (beides). Die Trefferzone ist `RESIZE_GRIP` = **10 px** breit (größer als
der sichtbare Griff in der Ecke) und liegt **vor** dem Fensterinhalt, aber
**hinter** den Titelleisten-Buttons und dem Titelleisten-Drag.

```rust
impl Desktop {
    fn resizing(&self) -> Option<WindowId>;
    fn cursor_shape(&self) -> cursor::Shape;      // Arrow/ResizeH/ResizeV/ResizeDiag
    fn resize_window(&mut self, id: WindowId, client_w: i32, client_h: i32) -> bool;
    fn toggle_maximize(&mut self, id: WindowId) -> bool;
    // Tastatur-Alternative (unverändert):
    fn resize_focused(&mut self, dw: i32, dh: i32) -> bool;
}
```

Ablauf: Pointer-Down auf einen Griff startet `resize_state { window_id, edge,
start_pointer, start_rect }` (Fenster wird fokussiert), Move aktualisiert das
Rect live, Release beendet und ruft **genau einmal** `App::resize(client_w,
client_h)`; während des Drags bekommt die App keinen Input und der Cursor
behält seine Resize-Form.

Wichtig für den Kernel: Absolute Geräte (Virtio-Tablet, USB-Maus mit absoluten
Koordinaten) rufen **`Desktop::pointer_move_to(x, y)`** auf — `set_cursor`
allein bewegt nur den Zeiger und lässt Drag/Resize-Gesten (und den
Startmenü-Hover) aus. Relative Geräte nutzen `pointer_move(dx, dy)`; beide
Wege klemmen die Position auf den Screen. Die aktive Kante wird im Akzentton gezeichnet, die
Ecke zeigt einen sichtbaren Griff.

Grenzen: Minimum = `App::preferred_size()`, aber nie unter **320x200** Client
(`MIN_RESIZE_W`/`MIN_RESIZE_H`); Maximum = Arbeitsfläche (Screen minus
Taskbar) ab der Fensterposition. Beides wird pro Achse geklemmt, es gibt keine
0-/negativen Größen; auf 320x200 werden die Grenzen zusammengeführt. Die
Tastatur-Variante `resize_focused` nutzt dieselben Minima.

Maximieren/Wiederherstellen: `□`-Titelbutton und **Doppelklick auf die
Titelleiste** toggeln; das `restored_rect` bleibt exakt erhalten, und das Glyph
wechselt zwischen „maximieren" (ein Quadrat) und „wiederherstellen" (zwei
versetzte Quadrate).

**Taskbar-Uhr**: `Desktop::set_clock("20:15")` kopiert den Text in einen festen
24-Byte-Puffer (keine Allokation; nimmt `&str` und `String`, gibt `true` bei
Änderung zurück), `Desktop::clock() -> &str`, `Desktop::set_clock_visible(bool)`
(Default an). Gerendert rechts vor `[F1] Hilfe` in `text_dim`, bei Platzmangel
gekürzt; ohne Text wird kein Platz reserviert.

**Tasten** (`Desktop::handle_key`; jede Taste geht zuerst an die fokussierte App,
das DE reagiert nur auf `KeyOutcome::Ignored`):

| Taste | Wirkung |
|---|---|
| `Tab` | nächstes Fenster (zyklisch, ohne Shift) |
| `F1` = `Key::F(1)` | Hilfe-Overlay ein/aus; `Key::Unknown` wirkt als Fallback für Backends ohne Funktionstasten |
| `F2` / `F3` / `F4` / `F6` | Terminal / Sysinfo / Dateien / GameBoy — **Legacy (Kernel-Ära)**; im aktuellen `de.elf` kommen Apps aus dem Startmenü (`/apps`-Auto-Discovery) |
| `F5` / `Strg+R` | Userland-Restart (global, vor Dialog/Menue/App) |
| `F9` | FPS/Profiler-Overlay ein/aus (global) |
| `F12` = `Key::F(12)` | Startmenü ein/aus (wie ein Klick aufs `rkos`-Logo) |
| `Esc` | Hilfe bzw. Startmenü schließen (solange eines offen ist, sieht die App das Esc nie) |
| `Strg+D` | fokussiertes Fenster schließen |
| `Strg+C` / `Strg+L` | gehen an die App (Terminal: Abbruch / Bildschirm leeren) |

> **LEGACY (Kernel-Ära):** `kernel/desktop.rs` existiert nicht mehr. Der Desktop ist
> `de.elf` (`/system/start`) und treibt den Loop selbst; Apps werden als Prozesse
> gestartet (siehe `docs/DE.md`/`docs/PROCS.md`). Der folgende Code zeigt nur das
> historische Hosting-Muster.

**Historische Kernel-Anbindung** (entfernt):

```rust
pub fn run(fb: &mut Framebuffer, ctx: ShellContext,
           keyboard: Option<VirtioInput>,
           package: Option<rkos_pkg::Pkg<'static>>) -> ! {
    let mut desktop = Desktop::new();
    desktop.set_launchers(&[(1, "Terminal"), (2, "Sysinfo"), (3, "Dateien"), (4, "GameBoy")]);
    // Bevorzugt LoadedApp aus /apps/terminal.elf, sonst TerminalApp(ctx).
    // Startmenü öffnet sich per Klick aufs Logo (oder F12) ohne Kernel-Code.
    // Schleife: take_launch()/handle_key -> render + ramfb::flush
}
```

## 3a. App-ABI (`rkos-app-abi`) — Legacy

**Status: Legacy.** Neue Programme werden als EL0-Prozesse gebaut
(`docs/PROCS.md`, `docs/STRUCTURE.md`); das App-ABI v2 wird nur noch von den
noch nicht portierten Apps (`sysinfo`, `files`, `gb`, `settings`, `nano`)
verwendet und mit Phase E samt Modloader/`appfs` entfernt. Die folgende
Beschreibung dokumentiert den Fallback-Pfad, nicht mehr die Zielarchitektur.

Die Legacy-Apps sind eigene ELF-Binaries. Der Kernel kennt nur diese
C-kompatible Schnittstelle (kein Rust-`App`-Trait über die Grenze):

```rust
// crates/app-abi/src/lib.rs
#[repr(C)] pub struct StrRef   { pub ptr: *const u8, pub len: usize }
#[repr(C)] pub struct Size     { pub w: i32, pub h: i32 }
#[repr(C)] pub struct Rect     { pub x: i32, pub y: i32, pub w: i32, pub h: i32 }
#[repr(C)] pub struct Framebuffer { base: *mut u8, width: u32, height: u32,
                                    stride_px: u32, pixel_format: u32 }
#[repr(C)] pub struct Palette  { /* 11 x Rgba, Feldreihenfolge wie rkos-de */ }

#[repr(C)] pub struct AppVTable {
    pub title:          extern "C" fn(*mut ()) -> StrRef,
    pub preferred_size: extern "C" fn(*mut ()) -> Size,
    pub draw:           extern "C" fn(*mut (), *mut Framebuffer, Rect, *const Palette),
    pub key:            extern "C" fn(*mut (), u32) -> u32,
    pub resize:         extern "C" fn(*mut (), i32, i32),
    pub destroy:        extern "C" fn(*mut ()),
}
#[repr(C)] pub struct AppExports { pub abi_version: u32, pub vtable: *const AppVTable }

// ABI v2: `vtable` zeigt auf AppVTableV2, dessen erstes Feld die v1-Tabelle ist.
#[repr(C)] pub struct AppVTableV2 {
    pub base: AppVTable,
    pub wants_animation: extern "C" fn(*mut ()) -> u32,
    pub set_data:        extern "C" fn(*mut (), *const u8, usize),
}
```

`ABI_VERSION = 2`; v1-Binaries (nur `AppVTable`) laden weiter (kein
`set_data`, keine Animation). Der Kernel liest `/roms/*.gb` und ruft
`set_data` nach `rkos_app_exports()` und vor dem ersten `draw` auf. Die Bytes
sind nur fuer die Dauer des Aufrufs gueltig; die App kopiert sie.

**Dateizugriff fuer Apps (Mount-Payload).** Apps haben kein `std::fs`. Damit
Terminal, Einstellungen und der Editor Dateien lesen/schreiben koennen, ruft
der Kernel `set_data` mit einem 40-Byte-Payload auf:

```text
0..8    Magic "RKOSMNT1" (0x524B_4F53_4D4E_5431, little endian)
8..16   Initramfs-Basis (u64), 16..24 Initramfs-Laenge (u64)
24..32  Zeiger auf Mount-Tabelle (u64), 32..40 Anzahl Mounts (u64)
```

Die App castet Zeiger/Laenge auf `&'static [rkos_terminal::mount::Mount]`
(Kernel-Initramfs und Mount-Tabelle leben fuer den ganzen Boot) und nutzt
`find_mount` + `MountFs` wie die Shell. Fehlt der Payload, bleibt die Tabelle
leer (nur RAMFS-lose Anzeige; Schreibversuche melden
`kein /disk gemountet`). Der Editor (`/apps/nano.elf`, App-Basis
`0x5050_0000`) implementiert das in `crates/apps/nano/src/fileio.rs`; Details
und Tasten stehen in `docs/APPS.md`.

Jedes App-ELF exportiert genau eine Funktion
`#[no_mangle] pub extern "C" fn rkos_app_exports() -> *const AppExports` und
wird mit `--entry=rkos_app_exports` gelinkt. Der zurückgegebene
`*const AppExports` ist zugleich der opake Handle (`*mut ()`), den die
vtable-Funktionen erhalten. `abi_version` ist aktuell **1**.

**Key-Kodierung** (`u32`): niederes Byte = Tag, obere 24 Bit = Zeichen.

| Tag | Bedeutung | Tag | Bedeutung |
|---|---|---|---|
| 0 | `Char(c)` (`c << 8`) | 8 | Right |
| 1 | Enter | 9 | Home |
| 2 | Backspace | 10 | End |
| 3 | Tab | 11 | Delete |
| 4 | Escape | 12 | Interrupt (Ctrl+C) |
| 5 | Up | 13 | Ctrl+L |
| 6 | Down | 14 | Ctrl+D |
| 7 | Left | 15 | Unknown |
| 16 | PageUp | 17 | PageDown |

`key()` liefert `0 = Handled`, `1 = Ignored`, `2 = Close`; PgUp/PgDn werden an
Apps weitergegeben (ABI-Tags 16/17, `rkos_app_abi::Key::PageUp/PageDown`).

**Linkadressen / Fenster** (`crates/modloader`, `elf.rs`):

| ELF | Linkadresse | Slot |
|---|---|---|
| `/apps/terminal.elf` | `0x5000_0000` | 1 MiB |
| `/apps/sysinfo.elf` | `0x5010_0000` | 1 MiB |
| `/apps/files.elf` | `0x5020_0000` | 1 MiB |
| `/apps/settings.elf` | `0x5040_0000` | 1 MiB |
| `/apps/nano.elf` | `0x5050_0000` | 1 MiB |

Alle Images müssen `ET_EXEC`, `EM_AARCH64`, little endian, ohne dynamische
Relokationen und mit 4 KiB-aligned `PT_LOAD`-Segmenten im Fenster
`0x5000_0000..0x5040_0000` liegen. `rkos_modloader::LoadedApp::load(image, fb)`

1. parst das ELF (`parse_image`, reine Host-testbare Logik),
2. mappt die Segmentbereiche per `rkos_mm::mmu::map_range` als `KERNEL_RWX`,
3. kopiert `p_filesz`-Bytes und nullt die BSS-Differenz,
4. macht `dc civac` + `ic iallu` + `dsb ish`/`isb`,
5. ruft `e_entry` (= `rkos_app_exports`) auf und prüft `abi_version`/vtable,
6. liefert einen `LoadedApp`, der `rkos_de::App` implementiert (Titel wird
   kopiert, `destroy` läuft im `Drop`).

Fehler werden als `LoadError` zurückgegeben (kein Panic); der Kernel loggt sie
und fällt auf die einkompilierten App-Crates zurück.

## 3b. System-Paket (`rkos-pkg`, RKPK)

`system.rkos` ersetzt das ustar-Initramfs. Es ist ein einzelner Blob
(Header, 48-Byte-Namen, 64-Byte-Eintraege, 16-Byte-aligned Daten) mit Pfaden
nach rkos-Konventionen: `/system/start` (erster Prozess), `/system/`, `/apps/`,
`/modules/`, `/etc/`, `/roms/` – kein `/init`, kein `/bin`.

```rust
// crates/pkg
pub struct Pkg<'a>;
Pkg::open(bytes: &'a [u8]) -> Result<Pkg<'a>, PkgError>;   // CRC/Offsets/Names
Pkg::build(entries: &[BuildEntry<'_>]) -> Result<Vec<u8>, PkgError>;
pkg.lookup("/system/start") -> Option<&[u8]>;
pkg.list("/apps") -> Vec<PkgEntry>;        // direkte Kinder, volle Pfade
pkg.entry("/apps/terminal.elf") -> Option<PkgEntry>;
pkg.is_dir("/system") -> bool;
pub struct BuildEntry<'a> { path, data, kind, executable, read_only }
```

Header: magic `RKP1`, version 1, `entry_count`, `data_off` (16-aligned),
`data_len`, CRC32 ueber `bytes[24..]`. Eintraege: `name[48]` ASCII,
type (0=Datei, 1=Verzeichnis, 2=Symlink reserviert), flags (executable,
read-only), `data_offset`/`data_size` relativ zu `data_off`. Der Builder legt
fehlende Elternverzeichnisse an und sortiert deterministisch.

Der Bootloader laedt `\EFI\BOOT\system.rkos` unveraendert als Blob und
uebergibt `BootInfo.package_base/package_size` (v3). Der Kernel parst es mit
`rkos-pkg` und mountet es read-only als `/`:

```rust
let pkg = rkos_pkg::Pkg::open(bytes).map_err(...)?;
let mut vfs = rkos_vfs::Vfs::from_pkg(pkg)?;   // PkgFs + TmpFs-Overlay
let start = vfs.read_file("/system/start")?;   // erster EL0-Prozess
```

Bauen: `scripts/build-apps.sh` erzeugt `build/apps/system.rkos`; das Paket
enthaelt `/system/start`, `/apps/*.elf`, `/modules/*.ko`, `/etc/*`, `/roms/*`.
Regression: `scripts/package-test.sh`.

## 4. Kernel-Treiber

```rust
// uart.rs
Uart::new() / init() / putc / puts / try_read() -> Option<u8> / impl fmt::Write

// ramfb.rs
ramfb::init(w, h) -> Option<Framebuffer>
ramfb::init_default() -> Option<Framebuffer>
ramfb::info() -> Option<FbInfo>          // addr, width, height, stride, fourcc, format
ramfb::set_mode(w, h) -> Result<(), RamfbError>  // fw_cfg neu schreiben, stride=w*4
ramfb::current_mode() -> Option<Mode>   // aktiver Modus
ramfb::modes() -> &'static [Mode]       // 800x600, 1024x768, 1280x720, 1280x800, 1920x1080
ramfb::mode_supported(w, h) -> bool     // <= MAX_WIDTH/MAX_HEIGHT
ramfb::last_error() -> Option<&'static str>
ramfb::flush(&Framebuffer)               // dc civac über den gesamten Puffer (Fallback)
ramfb::flush_range(&Framebuffer, x, y, w, h)  // dc civac nur für das Dirty-Rect
ramfb::enable_fp_simd()                  // CPACR_EL1.FPEN = 3 (NEON im Kernel!)
// RamfbError::{Unsupported, InvalidMode, FwCfg, Readback}

// Kernel-Mechanik (lib.rs, kein Theme/DE-Code):
apply_display_mode(fb, source, w, h) -> bool  // ramfb: set_mode + neue View + Flush
cycle_display_mode(fb, source) -> bool        // F9: nächster kuratierter Modus
// GOP: nur Log "display: GOP WxH (fest)", kein Schreibzugriff.
// Boot: display_width/height aus rkos-config, sonst 1024x768; Live-Reload
//       über den Settings-Poll, danach Desktop::set_screen_size (DE baut den
//       Compositor beim nächsten render_present auf die neue Größe um).

// virtio_mmio.rs
VirtioMmio::find(device_id) -> Option<Self>
queue_add_buffer(addr, len, device_writes) -> Option<u16>
queue_used_pop() -> Option<(u16, u32)>

// virtio_mouse.rs
VirtioMouse::init(screen_w, screen_h) -> Option<Self>
poll() -> Option<PointerEvent>   // Move { x, y } | Button { left, pressed } | Wheel { delta }
position() -> (i32, i32); buttons() -> (bool, bool); set_screen_size(w, h)

// virtio_input.rs
VirtioInput::init() -> Option<Self>
poll_event() -> Option<InputEvent>   // typ, code, value
poll_key() -> Option<Key>            // uebersetzt Linux-Keycodes (US-Layout)

// virtio_mmio.rs (Mehrqueue)
VirtioMmio::find_with_queues(id, &[u16]) -> Option<Self>
queue_add_chain_on(queue, &[(addr, len, device_writes)]) -> Option<u16>
queue_used_pop_chain_on(queue) -> Option<(u16, u32)>
config_u32(offset) / config_u64(offset) / device_features()

// virtio_snd.rs
VirtioSnd::init() -> Option<Self>
info() -> SndInfo                    // streams, jacks, stream_id, channels, rate, ...
write_frames(&[i16]) -> Result<usize, SndError>   // max. 1 Periode, Ring max. 2
drain() -> Result<(), SndError>
set_volume(u8) / volume() -> u8
underruns() -> u32
stop() -> Result<(), SndError>

// sound.rs (Kernel)
sound::init() / play(Sound) / service() / on_timer_tick()
sound::selftest()                    // Feature sound-selftest
```

## 4a. Dateisysteme (`rkos-vfs` + `fat32.ko`)

Der VFS-Rahmen enthaelt **keinen** FAT-Treiber. Konkrete Dateisysteme liegen in
ladbaren Modulen und melden sich ueber die Modul-ABI an:

```rust
// crates/module-abi (Auszug)
#[repr(C)] pub struct FsOps {
    pub name: *const u8,
    pub open:  extern "C" fn(path: *const u8, flags: u32, mode: u32) -> i32,
    pub close: extern "C" fn(handle: i32) -> i32,
    pub read:  extern "C" fn(handle: i32, offset: u64, buf: *mut u8, len: usize) -> isize,
    pub write: extern "C" fn(handle: i32, offset: u64, buf: *const u8, len: usize) -> isize,
    pub readdir: extern "C" fn(handle: i32, offset: u64, buf: *mut u8, len: usize) -> isize,
    pub stat:  extern "C" fn(path: *const u8, out: *mut FsStat) -> i32,
    pub mkdir: extern "C" fn(path: *const u8, mode: u32) -> i32,
    pub unlink: extern "C" fn(path: *const u8) -> i32,
    pub rename: extern "C" fn(from: *const u8, to: *const u8) -> i32,
    pub fsync: extern "C" fn(handle: i32) -> i32,
}
#[repr(C)] pub struct KernelApi { /* log, register_fs, unregister_fs, alloc,
                                      free, mmio_map, now_ms, block */ }
```

Rueckgaben sind `>= 0` bei Erfolg oder negative errno (`-2` ENOENT, `-5` EIO,
`-17` EEXIST, `-22` EINVAL, ...). `readdir(handle, offset, ...)` schreibt
gepackte Eintraege `[u8 kind][u32 name_len][name]` (`kind`: 0 Datei, 1
Verzeichnis, 2 Char-, 3 Blockgeraet); `offset` ist ein Byte-Offset in dieser
Liste. `stat` fuellt `FsStat { file_type, mode, size, inode, mtime_ms }`.

`fat32.ko` oeffnet das Daten-Blockgeraet in `init` als `"disk0"` ueber
`KernelApi.block` (`BlockApi` mit `read/write/flush/sectors`, 512-Byte-Sektoren)
und ruft `register_fs(b"fat32\0", &FsOps)` auf. Der Kernel waehlt das zweite,
nicht-ESP-virtio-blk-Geraet; das VFS kennt weder MMIO noch Geraeteauswahl.

VFS-Rahmen:

```rust
pub type MountId = u64;
pub struct Vfs<'a>;
Vfs::new() / empty() / from_pkg(pkg: Pkg<'a>)
Vfs::mount(path, Arc<dyn Fs>) -> Result<MountId, Errno>
Vfs::mount_pkg(pkg: Pkg<'a>) -> Result<(), Errno>          // Wurzel-Overlay
Vfs::mount_tmpfs()/mount_tmpfs_at(path); mount_devfs()/mount_devfs_at(path)
Vfs::register_fs(name, &'static FsOps) -> Result<(), Errno>
Vfs::unregister_fs(name) -> Result<(), Errno>
Vfs::mount_module(path, name) -> Result<MountId, Errno>
Vfs::mount_disk_module(name) -> Result<MountId, Errno>      // auf /disk
Vfs::unmount(id) -> Result<(), Errno>
Vfs::open/open_file/open_file_mode; stat/read/readdir/list/read_file/
Vfs::write_file/create/mkdir/rename/remove/fsync
```

Der Modul-Adapter (`ModuleFs`) uebersetzt Inodes↔Pfade und oeffnet fuer jede
Operation ein Modul-Handle; `FsOps` bleibt frei von VFS-Typen. `TmpFs`,
`OverlayFs`, `PkgFs` und `DevFs` bleiben im Rahmen; `PkgFs` liest das RKPK-Paket. Das `Fs`-Trait hat
optionale Schreibmethoden (Default `EROFS`): `write`, `truncate`, `create`,
`mkdir`, `unlink`, `rename`, `fsync`, `is_writable`, `entries`.
`FileTableState` bietet zusaetzlich `fsync(fd)`, `readdir(fd, out)` und
`ioctl(fd, request, kernel_ptr)`.

**Modul-Build:** `crates/modules/fat32/build-module.sh` baut die staticlib fuer
`aarch64-unknown-none`, linkt die Objekte mit `rust-lld -r` und schreibt
`build/modules/fat32.ko` (ET_REL, AArch64, Symbol `rkos_module_header`).
Ohne `fat32.ko` bleibt `/disk` unmountbar; der Boot laeuft mit
System-Paket/TmpFs weiter.

**`/dev`-Geraete.** `DevFs` liefert `console`, `null`, `tty`, `fb0`, `input0`
und `rtc`; die Provider werden vom Kernel ueber
`Vfs::set_framebuffer/set_input/set_rtc` installiert. `/dev/fb0` liefert
`read`-Infos, `mmap` (`MmapInfo { phys, len }`) und die RKIO-ioctls
`RKIO_FB_INFO`, `RKIO_FB_MODE_GET`, `RKIO_FB_MODE_SET`, `RKIO_FB_FLUSH`;
`/dev/input0` liest 8-Byte-Input-Records (nonblocking `EAGAIN`), `/dev/rtc`
8-Byte-UTC. `File::poll` meldet Bereitschaft fuer Konsole, Input, Pipes,
Sockets und Geraete; `ppoll`-Timeouts behandelt die Syscall-Schicht.

`FileTableState` implementiert zusaetzlich `memfd_create` (4 MiB Backing,
page-aligned `mmap`), `ftruncate`, `mmap`, `socket`, `socketpair`,
`bind`/`listen`/`accept`/`connect` (AF_UNIX-Pfadsockets) sowie
`sendmsg`/`recvmsg` mit **SCM_RIGHTS** (Descriptor-Klone werden in die
Empfaengertabelle installiert; zu viele Fds setzen `MSG_CTRUNC`).

## 4b. Input-Events (`/dev/input0`)

Der Kernel interpretiert Eingaben nicht: er schreibt die Events aller Quellen
(virtio-input, spaeter xHCI/HID) als Bytes nach `/dev/input0`. Der Desktop-Prozess
liest sie und entscheidet ueber die Politik (z. B. "letzte Quelle gewinnt");
das ist **keine** Kernel-Aufgabe (siehe [STRUCTURE.md](STRUCTURE.md)).

Implementiert und host-getestet in `rkos-hid::wire` (`encode`/`decode`); die
Crate bleibt frei von Kernel-, MMIO- und Framebuffer-Typen.

**Framing:** Folge von festen **8-Byte-Records, Little Endian**, ohne Header.
Ein `read()` liefert nicht zwingend ganze Records; der Leser puffert Reste.
Ungueltige Records werden uebersprungen (8 Bytes weiter).

| Offset | Groesse | Feld | Bedeutung |
|---|---|---|---|
| 0 | 1 | `kind` | `0x01` Key, `0x02` Move, `0x03` Button, `0x04` Wheel |
| 1 | 1 | `flags` | Bit0 pressed/absolute, Bits4-5 Quelle, Rest 0 |
| 2 | 2 | `code` | Key-Code bzw. Button-ID (LE) |
| 4 | 4 | `value` | Nutzlast (LE) |

| `kind` | `flags` | `code` | `value` |
|---|---|---|---|
| `0x01` Key | Bit0 = pressed | Key-Code unten | Unicode-Scalar bei `KEY_CHAR`, sonst 0 |
| `0x02` Move | Bit0 = 1 (absolut) | 0 | `x \| (y << 16)`, Pixel `0..=65535` |
| `0x03` Button | Bit0 = pressed | 0 links, 1 rechts, 2 mitte | 0 |
| `0x04` Wheel | Quell-Bits | 0 | Delta als vorzeichenbehaftetes `i8` |

**Key-Codes** (`code`, stabil):

| Code | Key | Code | Key |
|---|---|---|---|
| `0x0000` | `Char` (`value` = Unicode) | `0x000A` | `Home` |
| `0x0001` | `Unknown` | `0x000B` | `End` |
| `0x0002` | `Enter` | `0x000C` | `PageUp` |
| `0x0003` | `Backspace` | `0x000D` | `PageDown` |
| `0x0004` | `Tab` | `0x000E` | `Delete` |
| `0x0005` | `Escape` | `0x000F` | `Interrupt` (Ctrl+C) |
| `0x0006` | `Up` | `0x0010` | `CtrlL` |
| `0x0007` | `Down` | `0x0011` | `CtrlD` |
| `0x0008` | `Left` | `0x0012..=0x001D` | `F(1)..F(12)` |
| `0x0009` | `Right` | | |

**Quellen** in `flags` Bits 4-5: `0` unbekannt, `1` virtio-input,
`2` USB-HID/xHCI, `3` reserviert. Der Kernel taggt die Quelle beim Schreiben,
merged aber nicht und verwirft nichts. Rechts-/Mitteltaste (`code` 1/2) sind
fuer spaetere Revisionen reserviert; der Stufe-1-Decoder akzeptiert nur links.

**Beispiele** (Little Endian):
```
A press, USB-HID:      01 21 00 00 41 00 00 00
Move auf (1023,767):   02 11 00 00 FF 03 FF 02
Linksklick press:      03 11 00 00 00 00 00 00
Wheel -1:              04 10 00 00 FF FF FF FF
```

## 5. Bootloader

```rust
// main.rs
#[entry] fn main() -> Status            // Boot-Menü, dann Kernel oder UEFI-Terminal
// console.rs
UefiTextIo — TextIo über UEFI-Konsole + Serial (ANSI-Filter, CRLF, UTF-8)
// kernel.rs
kernel::boot_kernel(io, cmdline) -> Result<(), BootError>   // kehrt nie zurück
```

`boot_kernel` ist der **einzige** Ort, der das Kernel-ELF kennt; der Rest des Bootloaders
arbeitet nur mit `BootInfo`-Feldern.

## 6. Eine neue Komponente anbinden (Checkliste)

1. **Crate** unter `crates/<name>` mit `[workspace]`, `no_std` + `alloc`.
2. **Abhängigkeiten** nur abwärts (siehe [COMPONENTS.md](COMPONENTS.md)).
3. **Host-Tests** (`cargo test` im Crate) für die plattformfreie Logik.
4. **Trait statt Hardware**: Wenn die Komponente Ausgabe/Eingabe braucht, `TextIo`,
   `Framebuffer` oder `Canvas` nutzen – nie MMIO.
5. **Kernel-Anbindung**: eine Datei in `kernel/src/`, die die Komponente mit Treibern
   verbindet (wie `desktop.rs`). Kein weiterer Ort darf die Komponente direkt nutzen.
6. **QEMU-Test** in `scripts/` ergänzen und in [TESTING.md](TESTING.md) verlinken.


## Surface-Protokoll (Phase C, `docs/SURFACE.md`)

Der Desktop-Prozess ist der Compositor; Apps verbinden sich über AF_UNIX
`SOCK_SEQPACKET` auf `/run/de.sock`. Implementierung:

* `crates/surface` (`rkos-surface`, `no_std`): 8-Byte-Kopf, alle C→S- und
  S→C-Nachrichten (`HELLO`, `CREATE_SURFACE`, `ATTACH`, `DAMAGE`, `COMMIT`,
  `DESTROY`, `SET_TITLE`, `REQUEST_CONFIGURE`; `WELCOME`, `CONFIGURE`,
  `FOCUS`, `KEY`, `POINTER`, `CLOSE`, `FRAME_DONE`), Registry mit
  Stride-/Bounds-Validierung, Damage-Clipping, Pointer-Routing und die
  Client-API (`Surface::connect/create/attach/damage/commit/poll_event`).
* `crates/de-bin/src/surface_server.rs`: CREATE öffnet ein DE-Fenster, dessen
  `App::draw` den committeten Client-Puffer in den Backbuffer kopiert (der
  DE-Compositor macht daraus Row-Diff); ATTACH/DAMAGE/COMMIT aktualisieren
  Registry + Pixel, DESTROY/CLOSE schließen das Fenster, `sync` erzeugt
  `FOCUS`/`CONFIGURE` (bei DE-Resize) und reicht Tasten an das fokussierte
  Surface weiter.

**Status:** Protokoll, Registry, Damage, Routing und Server-Core sind
host-getestet (`crates/surface`, `crates/de-bin`). Der Socket-/`SCM_RIGHTS`-
Teil wartet auf die Kernel-/Syscall-Seite (`memfd_create`, `socket`,
`bind/listen/accept`, `sendmsg/recvmsg`, `poll`); bis dahin läuft der
Zwei-Prozess-QEMU-Test nicht, stattdessen `examples/surface_demo`
(`build/surface-demo.png`).

## RKIO (rkos-Display-ABI)

`de-bin/sys.rs` nutzt **RKIO**-Nummern aus `crates/abi` (`RKIO_FB_INFO` mit
`RkFbInfo { width, height, stride_px, format, addr }`, `RKIO_FB_MODE_GET/SET`,
`RKIO_FB_FLUSH`) — keine Linux-fbdev-Nummern (`0x4600/0x4602`) im rkos-Pfad.
Linux-ABI bleibt reine Kompatibilitätsschicht für Linux-Binaries. Der DE-Prozess
startet aus `/system/start` (Phase C, siehe `docs/PACKAGE.md`).

## Syscall-/Ressourcen-ABI (`rkos-syscalls`, Phase B/C)

Die Syscall-Tabelle (`crates/syscalls`) ist plattformunabhängig: sie spricht nur
die Traits aus `rkos-linux-abi` und enthält **keine** UI-, Fenster- oder
Theme-Typen. Ressourcen sind fds, Speicher und IPC.

### Dispatcher-Vertrag

```rust
pub struct SyscallCtx<'a> {
    pub mem: &'a mut dyn UserMemory,      // copy_*_user, validate_*, map_anon/map_phys/unmap
    pub files: &'a mut dyn FileTable,     // open/read/write/ioctl/mmap/pipe/socket/memfd
    pub console: &'a mut dyn Console,     // fd 0/1/2
    pub proc: &'a mut dyn ProcessApi,     // pid/exit/fork/execve/wait4/sleep
    pub brk: &'a mut u64,
    pub mmap_hint: &'a mut u64,
    pub epoch_ms: u64,                    // monoton
    pub clock: Option<&'a dyn Clock>,     // optional RTC (realtime_ms)
}
pub fn dispatch(&mut SyscallCtx, nr: u64, args: &SyscallArgs) -> SyscallResult;
```

Unbekannte Nummern → `ENOSYS`. Fehlerpfade allokieren nicht und panicken nicht.

### Neue/erweiterte Syscalls (Linux-AArch64-Nummern)

| NR | Name | Signatur (Register x0..) | Anmerkung |
|---:|---|---|---|
| 29 | `ioctl` | `fd, request, arg` | puffergrößen aus `rkos_linux_abi::ioctl`; VFS bekommt Kernel-VA |
| 46 | `ftruncate` | `fd, len` | memfd/Datei-Größe |
| 72 | `pselect6` | `nfds, readfds, writefds, exceptfds, timeout, sigmask` | Bitsets, max. 1024 fds |
| 73 | `ppoll` | `fds, nfds, timeout, sigmask, sigsetsize` | max. 64 fds, `POLLNVAL` bei falscher fd |
| 198 | `socket` | `domain, type, protocol` | AF_UNIX/SOCK_SEQPACKET |
| 199 | `socketpair` | `domain, type, protocol, sv` | schreibt zwei fds |
| 200 | `bind` | `fd, addr, addrlen` | `sockaddr_un`, max. 110 B |
| 201 | `listen` | `fd, backlog` | |
| 202 | `accept` | `fd, addr, addrlen` | schreibt `sockaddr_un` (leer) zurück |
| 203 | `connect` | `fd, addr, addrlen` | |
| 211 | `sendmsg` | `fd, msghdr, flags` | `SCM_RIGHTS` |
| 212 | `recvmsg` | `fd, msghdr, flags` | `SCM_RIGHTS`, `MSG_CTRUNC` |
| 220 | `clone` | `flags, stack, parent_tid, tls, child_tid` | aarch64-`fork`; `CLONE_PARENT_SETTID` wird geschrieben |
| 221 | `execve` | `path, argv, envp` | max. 64 Arg-/Env-Strings, je 4096 B |
| 242 | `accept4` | `fd, addr, addrlen, flags` | |
| 260 | `wait4` | `pid, status, options, rusage` | Status `i32` LE; `rusage` genullt |
| 279 | `memfd_create` | `name, flags` | `MFD_CLOEXEC`/`MFD_ALLOW_SEALING` |
| 214/215/222/226 | `brk`/`munmap`/`mmap`/`mprotect` | s. u. | |
| 61 | `getdents64` | `fd, dirp, count` | max. 4 KiB pro Aufruf, Cursor in der FileTable |
| 63/64 | `read`/`write` | `fd, buf, count` | fd 0–2 → Konsole, sonst FileTable |
| 216 | `mremap` | `old, old_len, new_len, flags, new_addr` | MAYMOVE/FIXED, kopiert über `UserMemory` |

Bereits vorhanden und weiterhin aktiv: `openat` 56, `close` 57, `pipe2` 59
(jetzt über `FileTable::pipe`, schreibt `{rfd, wfd}`), `lseek` 62, `dup` 23,
`dup3` 24, `fcntl` 25, `exit` 93, `exit_group` 94, `getpid` 172, `uname` 160,
`clock_gettime` 113, `clock_getres` 114, `clock_nanosleep` 115,
`nanosleep` 101, `gettimeofday` 169, `sysinfo` 179, `getrandom` 278, `futex` 98.

### `/dev/fb0`: RKIO (rkos-Display-ABI)

Der DE-Prozess spricht **RKIO**-Nummern (kein Linux-fbdev):

| Request | Wert | Richtung | Argument |
|---|---:|---|---|
| `RKIO_FB_INFO` | `0x524b1001` | out | `RkFbInfo` / `FbInfo` (24 B) |
| `RKIO_FB_MODE_GET` | `0x524b1002` | out | `RkFbMode` (8 B) |
| `RKIO_FB_MODE_SET` | `0x524b1003` | in | `RkFbMode` (8 B); `EINVAL` bei 0/zu groß, `EOPNOTSUPP` bei GOP |
| `RKIO_FB_FLUSH` | `0x524b1004` | – | ignoriert |

```rust
#[repr(C)] pub struct FbInfo { width: u32, height: u32, stride_px: u32,
                               format: u32, addr: u64 }   // 24 B
#[repr(C)] pub struct FbMode { width: u32, height: u32 }  // 8 B
// format: 0 = RGB32, 1 = BGR32, 2 = RGB565
```

`FBIOGETINFO`/`FBIOGETMODE`/`FBIOSETMODE`/`FBIOFLUSH` sind reine Rust-Aliase
für die vier RKIO-Werte. Linux-fbdev (`0x4600`/`0x4601`/`0x4602`) ist die
einzige Zahlen-Kompatibilitätsschicht; die Device-Implementierung bedient beide
Sätze, der DE benutzt ausschließlich `RKIO_FB_*`.

**mmap-Semantik:** `mmap(NULL, stride_px*height*4, PROT_READ|PROT_WRITE,
MAP_SHARED, fb_fd, 0)`. Die VFS liefert über `FileTable::mmap(fd, 0)` ein
`MmapInfo { phys, len }`; der Runner mappt die Seiten über
`UserMemory::map_phys(va, phys, len, prot)` (nur der DE-Prozess öffnet
`/dev/fb0` schreibend). `munmap` ruft `UserMemory::unmap` auf.

### SCM_RIGHTS / memfd

`sendmsg` sammelt die iovecs in einen Puffer und übergibt die fds des ersten
`SCM_RIGHTS`-cmsgs als `&[i32]`. `recvmsg` bekommt die fd-Kapazität aus
`msg_controllen`; die FileTable installiert die fds in der **aufrufenden**
Tabelle und liefert `(bytes, carried_fds)`. Ist `carried_fds > Kapazität`, setzt
die Syscall-Schicht `MSG_CTRUNC`. Layouts (aarch64): `msghdr` 56 B, `iovec`
16 B, `cmsghdr` 16 B (`len, level=SOL_SOCKET, type=SCM_RIGHTS`), `sockaddr_un`
110 B, `pollfd` 8 B.

`memfd_create` + `ftruncate(len)` + `mmap(MAP_SHARED)` ergeben den Shm-Puffer;
der DE validiert `stride`/`offset` gemäß `docs/SURFACE.md`.

### Fehlercodes (Auszug)

| Fehler | Situation |
|---|---|
| `EFAULT` | User-Pointer nicht gemappt (Copy/Validate scheitert) |
| `EINVAL` | Alignment, Länge 0, unbekannte Flags, `count`/Device-Fenster zu klein |
| `ENOMEM` | mmap-Adressraum/Heap erschöpft |
| `EBADF` | fd nicht offen (auch `sendmsg`/`recvmsg`/`ioctl`) |
| `ENOSYS` | unbekannte Syscall-Nummer oder fehlendes Trait-Backend |
| `ENOTTY` / `ENOTSUP` | unbekanntes ioctl bzw. nicht mappbares Gerät |
| `EAGAIN` | leerer Socket (`recvmsg`), futex-Wait |
| `MSG_CTRUNC` | Flag, wenn `SCM_RIGHTS`-fds nicht in `msg_control` passen |

### Pflichten der Implementierungen

* **Runner (`rkos-usermode::UserSpace`)**: `UserMemory::map_anon`,
  `map_phys`, `unmap` implementieren (Default: `ENOSYS`).
* **VFS (`rkos-vfs::FileTableState`)**: `mmap`, `ioctl` (RKIO), `memfd_create`,
  `ftruncate`, `socket`/`socketpair`/`bind`/`listen`/`accept`/`connect`,
  `sendmsg`/`recvmsg`, `File::poll` für `/dev/input0` und Sockets.
* **Prozessschicht**: `ProcessApi::fork`/`execve`/`wait4` (Default: `ENOSYS`).

Hinweis: `dup3` akzeptiert `O_CLOEXEC`, die `FileTable` führt aber noch keine
FD-Flags; `execve` schließt solche fds daher noch nicht.

### Tests

`cd crates/syscalls && cargo test --target x86_64-unknown-linux-gnu`:
**65 Tests** in `tests/{dispatch,memory,misc,event,process,socket,resources}.rs`
mit Vec-Mocks für `UserMemory`/`FileTable`/`Console`/`ProcessApi`/`Clock`:
Console-Write, Fault-Pfade, brk/mmap/munmap/mremap, fb0-INFO/SETMODE-1280x720/
GETMODE, fb-mmap+munmap, memfd+ftruncate+shared-phys, ppoll-Ready/Timeout/
`POLLNVAL`, pselect6, `SCM_RIGHTS`-Roundtrip inkl. `MSG_CTRUNC`, clone/execve/
wait4, getdents64, RTC vs. Monotonic, `u64::MAX`-Robustheit.
