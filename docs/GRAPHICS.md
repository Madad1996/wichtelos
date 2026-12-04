# rkos Grafik-API

Status: **verbindlich**. Dieses Dokument beschreibt die komplette Grafik-Kette
von der Hardware bis zur App. Es ist die Referenz für Treiber, Kernel-Dienst,
Desktop-Prozess und Anwendungen.

Verwandte Dokumente:

- [`SURFACE.md`](SURFACE.md) – Wire-Protokoll zwischen Apps und Desktop
- [`STRUCTURE.md`](STRUCTURE.md) – Schichtregeln (kein UI-Code im Kernel)
- [`DRIVERS.md`](DRIVERS.md) – ramfb-Treiberdetails
- [`APPS.md`](APPS.md) – „Neue App in 5 Minuten"

---

## 1. Überblick

```
┌──────────────────────────────────────────────────────────────┐
│ App-Prozess            surface-client (Shm-Puffer, Damage)   │
│                        rkos-gfx (2D, Font, Blending)         │
└───────────────▲──────────────────────────────────────────────┘
                │ AF_UNIX /run/de.sock, 8-Byte-Kopf, SCM_RIGHTS
┌───────────────┴──────────────────────────────────────────────┐
│ de.elf (Desktop)       Compositor, Fenster, Theme, Cursor    │
│                        schreibt in /dev/fb0 (mmap)           │
└───────────────▲──────────────────────────────────────────────┘
                │ mmap + ioctl(RKIO_FB_*)
┌───────────────┴──────────────────────────────────────────────┐
│ Kernel-Dienst          /dev/fb0, FbInfo, Moduswechsel        │
│ Treiber                ramfb (fw_cfg) / GOP (BootInfo)       │
└──────────────────────────────────────────────────────────────┘
```

Regeln:

1. **Nur der Desktop-Prozess schreibt in `/dev/fb0`.** Apps schreiben
   ausschließlich in ihre eigenen Shm-Puffer.
2. Der **Kernel zeichnet nichts** – er stellt Fläche, Modus und Cache-Pflege
   bereit.
3. **Damage-basiert**: es werden nur geänderte Bereiche kopiert (Row-Diff im
   DE, `present_kb`-Messung).
4. **Keine Linux-Grafiknummern** im rkos-Pfad; Linux-fbdev (`0x4600…`) existiert
   nur als Kompatibilitäts-Alias für Linux-Binaries.

---

## 2. Kernel-Seite

### 2.1 `FbInfo` / `RawFramebuffer` (`crates/common`, `crates/drivers`)

```rust
pub struct FbInfo {
    pub addr: u64,        // physische/identity-gemappte Adresse
    pub width: u32,
    pub height: u32,
    pub stride_px: u32,   // Pixel pro Zeile (>= width)
    pub format: FbFormat, // Rgb32 | Bgr32
}

pub struct RawFramebuffer { /* FbInfo: addr, width, height, stride_px, format */ }
impl RawFramebuffer {
    pub fn new(info: FbInfo) -> Option<Self>;
    pub fn write_pixel(&mut self, x: u32, y: u32, rgb: u32) -> bool;
    pub fn fill_span(&mut self, x: u32, y: u32, width: u32, rgb: u32);
    pub fn flush(&self);              // dc civac für Normal-Speicher
    pub fn flush_range(&self, x: u32, y: u32, width: u32, height: u32);
}
```

Quelle: `ramfb::init_default()` (QEMU `-device ramfb`) bevorzugt, sonst
`BootInfo.framebuffer` (GOP: fester Modus, Fläche schreibbar). Ohne beides: kein `/dev/fb0`.

### 2.2 Geräte-ABI (`crates/abi`, `rkos-abi`)

```rust
RKIO_FB_INFO     = 0x524b1001   // -> RkFbInfo (24 B)
RKIO_FB_MODE_GET = 0x524b1002   // -> RkFbMode (8 B)
RKIO_FB_MODE_SET = 0x524b1003   // <- RkFbMode (8 B)
RKIO_FB_FLUSH    = 0x524b1004   // kein Bereichsargument; flusht die Fläche

#[repr(C)] RkFbInfo { width, height, stride_px, format, addr }
#[repr(C)] RkFbMode { width, height }
```

Fehler: `EINVAL` (ungültiger Modus), `ENOTSUP` (GOP kann nicht umschalten),
`EIO` (Treiberfehler), `EACCES` (`/dev/fb0` schreibend ohne DE-Recht),
`ENODEV` (kein `/dev/fb0`). Linux-fbdev `0x4600/0x4601/0x4602` sind reine
Kompatibilitätsnummern; `crates/linux-abi` mappt sie intern auf dieselben
Handler.
`RKIO_FB_FLUSH` ignoriert seine Argumente derzeit und flusht die gesamte
sichtbare Fläche (der DE ruft es mit `0` auf).

### 2.3 `mmap`

- `mmap(/dev/fb0)` mappt `stride_px * height * 4` Bytes **Device/uncached**
  (auf ganze 4-KiB-Seiten aufgerundet). Maximal 1920×1080×4 ≈ 7,9 MiB; größere
  Modus-Requests lehnt der DE-Dienst vor dem Mapping ab.
- `PROT_WRITE` nur für den DE-Prozess (`/system/start`); andere Prozesse
  erhalten `EACCES`.
- Nach `RKIO_FB_MODE_SET` muss der DE **neu mappen** (Größe geändert); der
  Kernel unmappt die alte Fläche. Die neue Länge ist
  `stride_px * 4 * height`, maximal 1920×1080 = 8.294.400 Bytes.

### 2.4 Modi

- ramfb: 800×600, 1024×768, 1280×720, 1280×800, 1920×1080. Der statische
  ramfb-Backing-Store ist 1920×1080×4 ≈ 7,9 MiB groß (XRGB8888,
  `stride = width*4`); er ist **nicht** der DE-Compositor-Backbuffer (§3).
- GOP: fester Modus der Firmware; die Fläche ist schreibbar, `SETMODE`
  liefert `ENOTSUP`. Treiber: `ramfb::set_mode(usize, usize) ->
  Result<(), RamfbError>`, `current_mode()`, `modes()`.

---

## 3. Desktop-Seite (`crates/de`, `crates/de-bin`)

- **Compositor** (`rkos-compositor`, lazy im `Desktop`): Backbuffer in
  `width*height*4` Bytes, Row-Diff, `render_present(fb, cursor) -> u32`
  (Rückgabe = kopierte Bytes). Nur `PixelFormat::Rgb32` wird gepuffert;
  `Bgr32`/andere Formate nehmen den Direktpfad (jeder Frame full, Rückgabe =
  `width*height*bytes_per_pixel`). Erstes Frame, neues Ziel und Moduswechsel
  (Größenänderung) lösen einen **Full-Present** aus.
- **Backbuffer-Grenzen**: Der Backbuffer kommt aus dem 32-MiB-Heap des
  DE-Prozesses (`de.elf`, Free-List-Allokator mit `dealloc`), nicht aus dem
  Kernel-Framebuffer. 1024×768 = 3,0 MiB, 1280×720 = 3,5 MiB, 1280×800 =
  3,9 MiB, 1920×1080 = 7,91 MiB passen; der Heap muss zusätzlich Wallpaper-
  Quelle/Cache, Fenster und Surface-Puffer tragen. `Compositor::new` ist
  fallibel; schlägt die Allokation fehl, fällt der DE auf Direktpräsentation
  zurück (Log `de: direct presentation (compositor allocation failed)`). Im
  Direkt-Fallback ist `present_kb` 8192 (ein Vollbild).
- **Fenster**: Titelbar, Buttons, Resize-Griffe, Min/Max, Fokus, Taskbar,
  Startmenü, Cursor (siehe `docs/INTERFACES.md`).
- **Theme**: `rkos-theme` (`Palette`, `Theme::from_name`, `blit` für das Logo).
- **Präsentation**: `desktop.render_present(&mut fb, cursor)` +
  `io.present()` (RKIO_FB_FLUSH); Log `de: compositor …`,
  `de: first frame (full) presented`. Der DE-Prozess ruft heute immer mit
  `cursor = true` auf; die Rückgabe (kopierte Bytes) ist die Basis für
  `present_kb`, wird aber vom Prozess-Loop derzeit noch nicht selbst geloggt.
  Ein Moduswechsel läuft über `SysIo::set_display_mode` → re-mmap →
  `sync_display` (`Desktop::set_screen_size`, re-maximiert maximierte Fenster)
  → `render_present` erkennt die neue Größe und präsentiert full.

### 3.1 Compositor und RAM-Front-Schatten

`rkos-compositor` hält neben dem Backbuffer einen **RAM-Schatten** des zuletzt
präsentierten Frames (`shadow: Vec<u32>`, bei 1024×768 3 MiB). Der Row-Diff
vergleicht neue Backbuffer-Zeilen gegen diesen Schatten und kopiert nur
geänderte Zeilen nach `/dev/fb0`:

| Puffer | Speicher | Zugriff |
|---|---|---|
| Backbuffer | DE-Heap (`Vec<u32>`) | `Framebuffer::new_ram` → normale Stores |
| Front-Schatten | DE-Heap (`Vec<u32>`) | normale Loads |
| `/dev/fb0` | MMIO | `write_volatile` pro kopiertem Pixel |

Der Schatten vermeidet einen MMIO-Read pro Pixel (teuer unter TCG) und macht
`present_kb`/`dirty %` erst bezahlbar. `present_full_with_overlay` und
`present_with_overlay` nehmen zusätzlich ein rechteckiges `Overlay` (den
Direct-Surface, siehe 3.2) und kopieren dessen Zeilen direkt mit.

### 3.2 Direct-Surface für Surface-Clients

Ein deckender XRGB8888-Client, dessen Puffer das Fenster exakt füllt, kann
`App::direct_surface(rect, palette) -> Option<DirectSurface>` liefern
(`crates/de/src/app.rs`). `DirectSurface` enthält Zielrechteck, sichtbare
Breite/Höhe, Quell-Stride und die geteilten Pixel (`Arc<Vec<u32>>`).

Der WM nutzt den Pfad nur, wenn das Fenster oben liegt und **nichts** darüber
gezeichnet wird: kein späteres Fenster, kein Cursor (24×24-Box), kein offenes
Startmenü, keine Hilfe, kein Dialog und keine Taskbar-Überlappung
(`Desktop::direct_eligible`). Sonst fällt er auf `App::draw` in den Backbuffer
zurück. Im System-7-Theme und bei nicht exakt passender Surface-Größe ist der
Pfad ebenfalls aus.

Präsentiert wird über `rkos_compositor::Overlay`:

- `present_with_overlay` im normalen Frame (Backbuffer + Surface-Zeilen),
- `present_overlay_only` für reine Animationsframes: Wallpaper, Fenster und
  Taskbar werden übersprungen, nur die Surface-Zeilen kopiert.

Damit muss ein animierter Client (GameBoy, Doom) nicht erst in den Backbuffer
komponiert und dort erneut gediffed werden. Messwerte:
[PERFORMANCE.md](PERFORMANCE.md).

### 3.3 Behobener Fehler: Hover über Surface-Fenstern

Bis 21:41 machte ein Hover über einem Surface-Fenster dessen Client-Fläche
einfarbig (lila), die Surface-Pixel verschwanden. **Ursache:** `draw_window`
übersprang die Backbuffer-Komposition, sobald der Direct-Pfad nur *erlaubt*
war; ob er tatsächlich greift, entschied erst später `pick_direct_surface`.
Bei Ablehnung (Zeiger über dem Fenster) blieb die Client-Fläche stale und
wurde als Akzentfarbe präsentiert. **Fix:** `direct_eligible` entscheidet jetzt
**vor** dem Zeichnen; nur dann wird die Komposition übersprungen, sonst malt
die App normal (`crates/de/src/wm.rs`, Stand 21:41).

Belege: `build/hover-before.png` (alt, lila) vs. `build/hover.png` und
`build/hover-after.png` (Terminal-Inhalt unter dem Zeiger), `build/hover-gb.png`
(GameBoy) sowie `build/integration/b4-mac-03-hover-terminal.png` aus der
Abnahme.

### Hintergrundbilder (Bildpfad und Skalierung)

Der Wallpaper-Pfad ist:

```
Datei (/etc/wallpapers/*.png|*.jpg, /disk/wallpapers/*)
  -> rkos-image::Image::decode   (zune-png / zune-jpeg, no_std + alloc)
     Header-Pruefung: MAX_PIXELS 2.4 Mpx, MAX_DIMENSION 4096, 8 MiB Datei
  -> Image { width, height, rgba: Vec<u8> }        (RGBA8, Quelle im Desktop)
  -> rkos_image::scale_to_fit(screen_w, screen_h, Palette::desktop, Filter)
     fit() erhaelt das Seitenverhaeltnis, Letterbox wird gefuellt,
     Alpha wird ueber die Palette-Farbe komponiert
  -> Vec<u32> (0x00RRGGBB, screen_w * screen_h)    (Cache, 3 MiB bei 1024x768)
  -> Framebuffer::blit_rgb32(0, 0, screen_w, screen_h, &pixels)
     einmal pro Frame, VOR Fenstern/Taskbar/Cursor
```

- Decode + Scale laufen nur bei `set_wallpaper`, Settings-Reload mit
  geaendertem `wallpaper=` oder Moduswechsel (`set_screen_size`), nie pro
  Frame.
- `system7`: ohne explizites Wallpaper bleibt es beim 50-%-Dither; mit
  Wallpaper wird das Bild gezeichnet.
- `Framebuffer::blit_rgb32` schreibt auf `Rgb32` 32-Bit-Wörter – auf einem
  MMIO-`Framebuffer` volatile, auf einem RAM-View (`new_ram`/`from_slice`)
  normale Stores; auf `Bgr32`/`RGB565` wird konvertiert. Clipping ist wie bei
  `blit`.
- Speicher: Quelle max. 9,2 MiB RGBA (2,4 Mpx) + Cache `screen_w*screen_h*4`
  (1024×768 = 3 MiB, 1920×1080 = 7,9 MiB) + Compositor-Backbuffer. Der
  Free-List-Allokator gibt beide Puffer beim Wallpaper-Wechsel frei
  (gemessen: `de: heap used` bleibt bei ~10,1 MiB, auch nach einem Wechsel).
- Persistenz: `wallpaper=` landet in `/disk/rkos/settings.conf`; der Kernel
  bietet `fsync(2)`/`fdatasync(2)` (NR 82/83) und flusht beim `close`. Die
  Settings-App schreibt über `Sys::write_file`, dessen `close` den
  128-KiB-FAT-Cache leert; ein App-seitiger Scratch-Flush ist nicht mehr nötig.
- Offen: EXIF-Orientierung, ICC/Gamma, Thumbnails in der Auswahl und
  APNG-Animationen (nur das erste Frame wird dekodiert).

### Startmenü/Taskbar

- **Start:** Startmenü (Klick auf `rkos`, `F12`) mit den Einträgen aus
  `/apps` (Auto-Discovery, `.meta`, `launcher.conf`); ein Klick startet den
  Eintrag als Prozess (`de: menu start <pfad>`); ein bereits gestarteter Pfad
  wird nicht doppelt gestartet (`de: … already running, not spawning again`).
  Alternativ `run <name|pfad> [args…]` im Terminal (die
  Shell erkennt `/apps`-ELFs als Kommandos, Name = Dateiname ohne `.elf`).
- Der DE öffnet beim Start einmalig `/apps/terminal.elf` als Shell.
- Logo (`rkos_theme::logo::LOGO_SMALL`, 24×24, Alpha-Blending)
- Uhr/Datum aus `clock_gettime(CLOCK_REALTIME)` (RTC)

---

## 4. App-Seite

### 4.1 `rkos-gfx` (2D)

Reine Software-Rasterung, `no_std`, ohne Hardwarezugriff:

```rust
Framebuffer::new(ptr, width, height, stride_px, format)       // MMIO, volatile
Framebuffer::new_ram(ptr, width, height, stride_px, format)   // RAM, normale Stores
Framebuffer::from_slice(&mut [u32], width, height, stride_px, format)
set_pixel, get_pixel, clear, fill_rect, draw_line, draw_circle,
blit, blit_rgb32, blit_rgb32_strided, draw_bitmap, draw_text,
draw_text_scaled, scroll_up
Color::blend_over
```

Clipping ist Pflicht; keine Allokation pro Zeichen. `is_volatile()` sagt,
welcher Zugriffspfad aktiv ist. RAM-Views fassen Zeilen mit `fill`/
`copy_from_slice` zusammen; MMIO-Views bleiben bei Einzelstores.

### 4.2 `surface-client`

```rust
let mut c = Client::connect(UnixTransport::connect("/run/de.sock")?, "terminal")?;
c.create(w, h)?;                       // 2 Shm-Puffer (memfd + mmap)
let mut buf = c.buffer()?;             // SurfaceBuffer (XRGB8888)
if let Some(mut fb) = buf.framebuffer() {
    fb.fill_rect(...);                 // rkos-gfx-View, Clip auf die Surface
}
c.damage(x, y, w, h);
c.commit()?;                           // ATTACH + DAMAGE + COMMIT
while let Some(ev) = c.poll_event()? { /* CONFIGURE, FOCUS, KEY, ... */ }
```

- Doppelpufferung, Damage-Union/Clipping, `FRAME_DONE`-Backpressure.
- `CONFIGURE` → neue Puffer anlegen und neu zeichnen.
- Details: [`SURFACE.md`](SURFACE.md).
- **Terminal:** `crates/apps/terminal-shell` verbindet so, zeichnet
  `TerminalApp::draw` in den `SurfaceBuffer` und committet nur bei
  `KEY`/`CONFIGURE`/`FOCUS`. `crates/terminal` bietet zusaetzlich
  `surface::SurfaceIo` (Feature `surface`) als `TextIo`-Adapter fuer den
  LineEditor-Pfad; host-getestet, im Terminal-Prozess noch nicht verdrahtet.

### 4.3 Eingabe

- Tastatur über `KEY`-Events (nur fokussiertes Fenster). Kodierung: druckbare
  Zeichen als `0x8000 | ASCII`, Sondertasten als Linux-Codes
  (`Escape 1, Enter 28, Tab 15, Backspace 14, Home 102, Up 103, PageUp 104,
  Left 105, Right 106, End 107, Down 108, PageDown 109, Delete 111,
  F1..F12 59..68/87/88`), Ctrl+C/L/D als `0x8003/0x800c/0x800d`; `mods`
  nutzt Bit 2 fuer Ctrl. `rkos_terminal::surface::key_from_linux` und
  `crates/apps/terminal-shell::key_from_code` bilden beides ab.
- Pointer über `POINTER` (Move/Enter/Leave/Button/Wheel).
- Rohformat `/dev/input0` (nur für den DE): 8-Byte-Records
  `kind|flags|code|value` (`docs/INTERFACES.md` 4b).

### 4.4 DPI / Auflösung

- Apps bekommen ihre Clientgröße über `CONFIGURE` und richten sich danach.
- Auflösungswechsel macht ausschließlich der DE (`RKIO_FB_MODE_SET` aus
  `Settings.display_width/height`): neu mappen, `Desktop::set_screen_size`
  (maximierte Fenster werden auf die neue Arbeitsfläche re-maximiert), dann
  Full-Present; `restore_rect` bleibt unverändert.

---

## 5. Tests & Messgrößen

| Test | prüft |
|---|---|
| `scripts/display-test.sh` | HEAD-Baseline: Moduswechsel 1024×768 → 1280×720, GOP read-only; der Userland-Lauf (de-bin/RKIO + Re-Mmap) folgt nach der `/system/start`-Basis |
| `scripts/flicker-test.sh` | Row-Diff: max. Pixeländerung, 0 Frames > 1 %, `present_kb` |
| `scripts/qemu-mouse-test.sh` | Maus/Tastatur, Fenster, Startmenü |
| `crates/de` / `crates/de-bin` / `crates/surface` / `crates/surface-client` | Compositor, Resize, Protokoll, Client |
| `crates/apps/terminal-shell` | Surface-Fenster (Client), `KEY`-Mapping, Render in `SurfaceBuffer` |
| `crates/gfx` | 2D-Primitive, Font, Blending, Clipping |

Zielwerte: `present_kb < 16` im Steady-State, Pixeländerung bei Mausbewegung
< 0,1 %, keine Frames > 1 %. Das gilt nur für den `Rgb32`-Row-Diff und
Modi, deren Backbuffer in den 32-MiB-DE-Heap passt; `Bgr32` (bei 1024×768:
`present_kb = 3072`) ist eine Vollbild-Präsentation. Ein Wallpaper ändert nur
den Inhalt des ersten Frames/dirty Frames, nicht den Row-Diff-Mechanismus.
Gemessene FPS/Werte und die Flaschenhälse: [PERFORMANCE.md](PERFORMANCE.md).

---

## 6. Regeln für neue Grafik-Features

1. Hardware → Treiber (`crates/drivers`), **keine** Fenster-/Theme-Logik.
2. Kernel-Dienst nur Geräte-ABI (`/dev/fb0`, `RKIO_*`), **kein** Zeichnen.
3. Alles Sichtbare in `crates/de`/`de-bin`/`rkos-theme`/`rkos-gfx`.
4. Apps zeichnen in Shm, nie in `/dev/fb0`.
5. Neue ioctls: rkos-eigene Nummern in `crates/abi`, Linux-Aliase nur in
   `linux-abi`.
6. Jede Änderung an der Kette braucht einen Test in der Tabelle oben;
   Moduswechsel immer inklusive Re-Mmap und `Desktop::set_screen_size`.
