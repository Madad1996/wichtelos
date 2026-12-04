# rkos Desktop (DE)

Status: **verbindlich**. Der Desktop ist ein **Userland-Prozess**
(`/system/start` = `de.elf`), kein Kernel-Code.

## 1. Aufbau

```
crates/de       Bibliothek: WM, Compositor-Anbindung, Theme-Glue, Cursor
crates/theme    Paletten, Theme (re-exportiert rkos_config::ThemeName), Logo-Bitmaps, blit()
crates/compositor Row-Diff-Backbuffer
crates/de-bin   der Prozess: _start, Allocator, Event-Loop, Syscalls, Launcher
crates/surface  Surface-Protokoll (Wire + Registry) fuer Fremd-Fenster (Details: docs/SURFACE.md)
de-bin/socket.rs AF_UNIX-Transport (bind/accept4/recvmsg/sendmsg + SCM_RIGHTS)
```

`de.elf`: ET_EXEC, Entry `0x6000_0000`, Heap in BSS (32 MiB, Free-List-
Allokator mit `dealloc`; frueher ein Bump-Allokator ohne Freigabe).
Start über `/system/start` (PID 1), erbt das RKPK-Paket als `/`.

## 2. Loop

```
poll /dev/input0        -> pointer_move_to / handle_key / pointer_button
                          (8-Byte-rkos-HID-Wire, Teil-Reads gepuffert)
Surface-Socket: accept/recvmsg -> SurfaceServer::handle -> Events per sendmsg
jeder Frame: sync_display -> bei Groessenaenderung Desktop::set_screen_size
                          (re-maximiert maximierte Fenster; restore_rect bleibt)
1x/s: settings reload   -> Theme/Clock/Volume; Display via RKIO_FB_MODE_SET (SysIo)
audio: 20-ms-Chunks (S16 stereo 48 kHz) -> /dev/snd, Boot-Chime ~300 ms,
       Klick bei Mausklick, Error-Beep bei fehlgeschlagenem App-Start
       (ohne /dev/snd still)
1x/s: reap_children     -> wait4(-1, WNOHANG), beendete pids entfernen
1x/s: Geister-Sweep     -> kill(pid, 0) fuer Surface-Clients, tote Fenster schliessen
1x/s: launcher refresh  -> /apps-Signatur + launcher.conf
Tasten: F5/Strg+R       -> Userland-Restart (reboot(2), privates Kommando)
        F9              -> FPS/Profiler-Overlay ein/aus
        F1/F12          -> Hilfe/Startmenue
Pointer-Move             -> Debug-Log "de: pointer x=.. y=.." (max. 1x/100 ms)
render_present(fb, true) -> Row-Diff in /dev/fb0 + FBIOFLUSH
                          (Rgb32: Backbuffer; Bgr32: Direktpfad)
                          (erstes Frame / Moduswechsel: Full-Present)
60-Hz-Pacing
```

## 3. Fenster

- Titelleiste 24 px, zentrierter Titel, `– □ ×`, Fokus-Akzentlinie
- Resize: Kanten/Ecke, 10 px Trefferzone, Min = `max(preferred, 320×200)`,
  Max = Arbeitsfläche; `CONFIGURE` an Surface-Clients
- Max/Restore: `□`, Doppelklick auf Titel, `restore_rect` bleibt exakt
- Taskbar: Logo (24×24, Alpha-Blending) + „rkos", Fenster-Buttons, Uhr,
  `[F1] Hilfe`; Uhr zeigt `--:--`, solange `CLOCK_REALTIME` 0 ist
- Startmenü: Logo-Kopfzeile, Einträge aus `/apps` (Auto-Discovery)
- Surface-Server: `de: surface server ready (/run/de.sock)`, pro Client
  `de: surface client connected (client N)`; HELLO → WELCOME
- Beim Start wird einmalig `/apps/terminal.elf` per `clone`+`execve` gestartet;
  schlägt das fehl, erscheint ein Hinweis-Fenster („Shell folgt (Phase D)")

## 4. Startmenü / Launcher

- **Auto-Discovery nur `/apps`**: Datei mit `.elf`-Endung oder mit
  regulaere Datei (`DT_REG` via `getdents64`; Magic/Exec-Bit werden nicht
  gelesen, die `.elf`-Endung genuegt), Name aus Dateiname;
  optional `.meta` (`label`, `icon`, `order`, `hidden`)
- Reihenfolge: eingebaute Defaults → `/etc/launcher.conf` →
  Override `/disk/rkos/launcher.conf` (gleicher Name/Pfad ersetzt)
- Max. 12 Einträge, Sortierung `order` dann Name, Refresh 1×/s
- Änderung der Discovery erhält Fenster und Fokus
- Fehlgeschlagener Auto-Start/Launcher-Start öffnet ein Hinweis-Fenster statt
  still zu bleiben; `Server::bind`-Fehler loggt `de: surface server unavailable
  (…)` und zeigt ein Hinweis-Fenster

## 5. Theme & Logo

- `rkos-theme`: `Palette` (Orchis Dark/Classic/Light/System 7), `Theme::from_name`,
  `set_theme`/`current`, global; `ThemeName` selbst lebt in `rkos-config` und
  wird von `rkos-theme` re-exportiert (ein Serialisierungsformat, ein Label).
- Logo: `rkos_theme::logo::{LOGO_SMALL, LOGO_MEDIUM, blit}` (RGBA8, Alpha).
- Einstellungen (Theme, Akzent, Uhr, Zeitzone, Anzeige) kommen aus
  `rkos_config::Settings` (Datei `/disk/rkos/settings.conf`).
- Splash: beim Start ~400 ms `LOGO_MEDIUM` + „rkos 0.2.0"; `splash=0`/`off`
  in `Settings.extra` überspringt ihn.
- Display: RKIO (`RKIO_FB_INFO/MODE_GET/MODE_SET/FLUSH`, `RkFbInfo`/`RkFbMode`
  aus `rkos-abi`); Linux-fbdev-Nummern werden im rkos-Pfad nicht verwendet.
  Modi: 800×600, 1024×768, 1280×720, 1280×800, 1920×1080 (ramfb; GOP read-only).
- Präsentation: `Desktop::render_present(fb, true)` puffert nur `Rgb32`
  (`width*height*4` aus dem 32-MiB-DE-Heap; 1024×768 = 3 MiB, 1920×1080 =
  7,91 MiB). `Bgr32`/GOP rendert direkt und liefert die volle Frame-Größe
  zurück; Logs `de: compositor …` / `de: first frame (full) presented` bzw.
  `de: direct presentation (…)`. Der Heap ist ein Free-List-Allokator mit
  `dealloc` (32 MiB BSS), damit grosse Wallpaper-Puffer beim Wechsel wieder
  freigegeben werden.
  Nach `RKIO_FB_MODE_SET`
  wird neu gemappt, `set_screen_size` re-maximiert, `render_present` macht
  einen Full-Present.

## 5.1 Hintergrundbilder

Der Desktop kann statt des Theme-Hintergrunds ein Bild anzeigen.
Dekodierung und Skalierung liegen im eigenen Crate `crates/image`
(`rkos-image`, `no_std` + `alloc`), die DE-Anbindung in `crates/de`.

**Formate**

- **PNG** (Pflicht): Greyscale, Grey+Alpha, RGB, RGBA und Palette; Bit-Tiefen
  1/2/4/8/16 (16 Bit wird auf 8 Bit reduziert), alle Standardfilter, Adam7-
  Interlace und `tRNS`.
- **JPEG**: Baseline und Progressive, Greyscale/YCbCr (CMYK konvertiert
  `zune-jpeg`). EXIF-Orientierung wird nicht angewendet.
- Alles andere (GIF, BMP, WebP, TIFF, unbekannte Magic) liefert
  `ImageError::Unsupported` und der DE bleibt beim Theme-Hintergrund; der
  Fehler steht als `de: wallpaper <pfad>: ...` im Log.

**Grenzen** (`rkos-image`)

| Grenze | Wert | Verhalten |
|---|---|---|
| `MAX_PIXELS` | 2.400.000 | `TooLarge` **vor** der Pixel-Allokation (Header wird zuerst geparst) |
| `MAX_DIMENSION` | 4096 | eine Seite darf 4096 px nicht ueberschreiten |
| `MAX_FILE_BYTES` | 8 MiB | die Datei wird als Ganzes gelesen |
| `MAX_SCALED_PIXELS` | 8.400.000 | Zielpuffer (3840x2160) |

Ein 4096x4096-PNG (16,7 Mpx) wird also sauber abgelehnt, statt den 32-MiB-
Heap zu sprengen.

**Skalierung und Cache**

- `Desktop::set_wallpaper(Image)` speichert das dekodierte RGBA-Bild als
  Quelle und erzeugt **einmalig** einen bildschirmgrossen `0x00RRGGBB`-Puffer
  (`rkos_image::scale_to_fit`): Seitenverhaeltnis erhalten, zentriert, Rest mit
  `Palette::desktop` gefuellt (Letterbox, keine Verzerrung). Transparente
  Pixel werden ueber diese Farbe komponiert.
- Filter: `WALLPAPER_FILTER = Filter::Bilinear` (Integer-Fixed-Point, 2x2);
  `Filter::Nearest` steht fuer schnelle Varianten bereit.
- Pro Frame wird nur der gecachte Puffer per `Framebuffer::blit_rgb32` vor den
  Fenstern gezeichnet - kein Decode/Skalieren im Frame.
- `Desktop::set_screen_size` skaliert bei einem Moduswechsel aus der
  gespeicherten Quelle neu; `Desktop::set_theme` ebenso, weil sich die
  Letterbox-Farbe aendert. `render_present` erkennt die neue Groesse und
  praesentiert full.
- `Desktop::clear_wallpaper()` (Settings-Wert `none`) schaltet zurueck auf
  Theme-Hintergrund. Bei `theme=system7` gilt das Schachbrett nur, solange
  **kein** Wallpaper explizit gesetzt ist; ein gesetztes Bild hat Vorrang.
- Der DE-Prozess laedt das Bild beim Start und bei jedem Settings-Reload
  (`apply_settings`, 1x/s) neu, wenn sich `wallpaper=` geaendert hat. Vor dem
  Dekodieren wird der alte Puffer freigegeben; der Free-List-Allokator gibt
  Decode- und Skalierpuffer beim Wechsel wieder frei.

**Auswahl und Persistenz**

- Settings-App, Zeile „Hintergrund": `none` plus alle `.png`/`.jpg`/`.jpeg`
  aus `/disk/wallpapers/` und `/etc/wallpapers/` (alphabetisch, versteckte
  Dateien ignoriert); ein konfigurierter Pfad ausserhalb dieser Verzeichnisse
  bleibt als eigener Eintrag waehlbar.
- Die Auswahl wird sofort in `settings.conf` geschrieben (Live-Anwendung ueber
  den 1-s-Poll) und beim naechsten Boot wieder gelesen;
  `wallpaper=/etc/wallpapers/berge.png` bzw. `wallpaper=none`.
- Beispielbilder liegen unter `assets/wallpapers/` und werden von
  `scripts/build-apps.sh` nach `/etc/wallpapers/` gepackt
  (`scripts/make-wallpapers.py` erzeugt sie neu). Eigene Bilder legt man zur
  Laufzeit in `/disk/wallpapers/` (persistente FAT32-Platte); solche Bilder
  werden nicht ins Repository committet (`.gitignore`).

**Logzeilen**

```
de: wallpaper /etc/wallpapers/berge.png 1200x800 -> 1024x768 Bilinear (15 KiB)
de: wallpaper none (theme background)
de: wallpaper /disk/wallpapers/kaputt.png: corrupt image: PNG data
```

**Beleg (QEMU, 1024x768, FAT-Datenplatte `/disk`)**

- `docs/wallpaper.png` - Auswahl „Hintergrund: berge.png" in der Settings-App,
  Bild sofort hinter Terminal/Einstellungen sichtbar (`Gespeichert
  (/disk/rkos/settings.conf)`),
- `docs/wallpaper-reboot.png` - derselbe Datentraeger nach einem Reboot:
  Hintergrund ist ohne Zutun wieder da,
- `docs/wallpaper-settings-reboot.png` - Settings-App nach dem Reboot zeigt
  „Hintergrund: berge.png" (aus `/disk/rkos/settings.conf` gelesen).
- `docs/wallpaper-jpeg.png` - JPEG-Pfad live (`wald.jpg`, 1024x640) im
  System-7-Theme: das explizit gesetzte Bild hat Vorrang vor dem
  Schachbrett-Hintergrund.
- Gemessener DE-Heap nach dem Laden: `de: heap used=10146784/33554432`
  (Kompositor + 3,8 MiB RGBA-Quelle + 3,1 MiB Skalencache + Fenster); nach
  einem Wallpaper-Wechsel bleibt der Wert konstant, die alte Quelle wird also
  freigegeben.

**Persistenz-Hinweis**

Der Kernel bietet `fsync(2)`/`fdatasync(2)` (NR 82/83) und flusht eine Datei
beim `close` in den FAT32-Write-back-Cache. Die Settings-App schreibt über
`Sys::write_file`, das den Deskriptor schließt; ein separater App-Flush ist
deshalb nicht nötig (der frühere `flush_pending_writes`-Umweg ist entfallen).

## 5.2 Tastenkürzel

| Taste | Wirkung |
|---|---|
| `F5`, `Strg+R` | Userland-Restart (DE beendet sich, Kernel startet `/system/start` neu) |
| `F9` | FPS/Profiler-Overlay ein/aus |
| `F1` | Hilfe ein/aus |
| `F12`, Klick auf `rkos` | Startmenü ein/aus |
| `Tab` | nächstes Fenster fokussieren |
| `Strg+D` | fokussiertes Fenster schließen |
| `Esc` | Hilfe schließen |

`F5`/`Strg+R` wirken auch bei offenem Dialog, Menü oder Hilfe; das erledigt der
Prozess-Owner (`de-bin`) nach `Desktop::take_restart_request`. Die Hilfe listet
außerdem noch `F2–F8` („Apps oeffnen (Kernel)") – das ist Legacy aus der
Kernel-Ära; im Userland-DE haben diese Tasten keinen Handler. Apps startet man
über `run <name>` im Terminal.

## 5.3 Userland-Restart

Der DE startet nicht den Kernel neu, sondern nur das Userland:

1. `de-bin` ruft `reboot(2)` mit den Linux-Magic-Werten und dem privaten
   Kommando `RK_REBOOT_CMD_USERLAND_RESTART` (`0x524b_5253`, `crates/abi`) in
   `a2` auf.
2. Der Kernel akzeptiert das Kommando **nur von PID 1** (`process.rs`,
   `NR::reboot`) und setzt `ProcessService::request_userland_restart`.
3. Der DE beendet seinen Loop (`finished = true`); PID 1 endet.
4. `process::run` sieht die Anfrage, ruft `service.shutdown_all()` (alle
   Adressräume, Zombies und Thread-Gruppen), `files.reset_user_fds()` (Fds,
   Sockets, Memfds) und `rkos_vfs::reset_shm_arena()` auf und startet
   `/system/start` frisch.

Logs:

```
de: restart requested (F5)
proc: userland restart requested by pid 1
proc: userland restart
proc: userland restart (pid 1 exit code 0)
proc: userland restart freed 3 process slots
proc: userland restart: fresh /system/start
```

Der DE-Heap bleibt über Generationen stabil (gemessen: 9.549.936 →
12.702.640 von 33.554.432 Bytes, danach konstant). Ein `reboot` **ohne** dieses
Kommando behält die Linux-Bedeutung (harter PSCI-Reset). Beleg:
`build/agents/de-restart/evidence.txt`.

## 5.4 FPS/Profiler-Overlay (F9)

`crates/de/src/overlay.rs` zeichnet ein MangoHud-artiges Panel oben links, ohne
Allokation und ohne Syscall im Zeichenpfad. Der Prozess-Owner füttert es:

| Zeile | Inhalt |
|---|---|
| `FPS … \| … ms (min … / max …)` | `1000 / mittlere Frame-Zeit` über 1 s; min/max über 120 Frames |
| Sparkline | 60 Balken, einer pro Frame, 16,67 ms als Untergrenze |
| `heap …/… MiB` | DE-Allokator; rot ab 90 % |
| `procs`, `surfaces` | lebende Prozesse (`kill(pid,0)`) bzw. Surface-Clients |
| `dirty … %` | zuletzt präsentierter Dirty-Anteil |
| `frame bytes …` | kopierte Bytes des letzten Frames |
| `#<client> <name> <fps>` | pro Surface-Client, fps aus dem `FRAME_DONE`-Zähler |

F9 wirkt global (auch über Fenster, Menü und Dialog). Die Hilfe (F1) listet
F5, F9 und Strg+R.

## 6. System 7 (1-Bit-Look)

`theme=system7` aktiviert eine konsequent schwarz-weisse Oberflaeche. Die
Umschaltung ist ein normales Theme: `ThemeName::System7`,
`Palette::system7()` (Flag `Palette::system7`), `Theme::from_name("system7")`.
Akzent und Eckenradius werden fuer dieses Theme ignoriert (Radius 0).

**Palette und Desktop**

- nur Schwarz und Weiss; Fensterflaechen weiss, Text/Rahmen/Schatten schwarz,
- Desktop als 50-%-Schachbrett (`crates/de/src/system7.rs::dither`),
- kein Verlauf, keine runden Ecken, keine Elevation.

**Fenster-Chrome** (`draw_system7_window`)

- 1-px schwarzer Rahmen, harter schwarzer Schatten 2 px nach rechts/unten,
- gestreifte Titelleiste: aktiv eine schwarze Zeile alle 2 px, inaktiv alle
  4 px (blasser); Titel zentriert auf freigestellter Flaeche,
- Schliessen-Kaestchen (11x11, leer) links, Zoom-Kaestchen (11x11 mit kleinem
  Quadrat) rechts; **kein** Minimieren-Kaestchen,
- Groessen-Kaestchen unten rechts; die 10-px-Resize-Zone bleibt,
- Surface-Clients malen mit ihrer eigenen Palette; im System-7-Look werden
  ihre Pixel per Helligkeit auf Papier (weiss) und Tinte (schwarz) reduziert
  (`App::paints_own_palette` + `threshold_to_1bit`).

**Menueleiste oben (22 px)**

- ersetzt die Taskbar: `rkos` links (oeffnet das vorhandene Startmenue),
  `File`/`Edit`/`Special` als Platzhalter mit Trennlinien, rechts Datum + Uhr
  (`Desktop::set_date` + `Desktop::set_clock`), Abschluss mit 1-px-Linie,
- Arbeitsflaeche beginnt bei `y = 22`; Fenster koennen nicht darunter gezogen
  werden (`workspace()`),
- das Startmenue klappt von der Menueleiste nach unten auf, Auswahl invertiert.

**Dialoge, Buttons, Scrollbalken**

- Buttons sind rechteckig mit 1-px-Rahmen; gedrueckt wird die Flaeche
  schwarz und die Beschriftung weiss (Invertierung); Default-Buttons haben
  eine zweite Innenlinie,
- `Desktop::show_dialog`/`show_dialog_with` oeffnen einen modalen Dialog
  (`Dialog`): Doppellinien-Rahmen, gestreifte Titelzeile, Meldungstext,
  `OK`/`Abbrechen`; Enter = OK, Escape = Abbrechen, Klick auf die Buttons,
  Ergebnis ueber `take_dialog_result()`,
- Scrollbalken-Primitive (`system7::scrollbar`): 16 px breit, Pfeilkaestchen an
  beiden Enden, gerasterter Thumb; im DE selbst gibt es derzeit keine
  Scrollbalken (nur Apps), die Primitive liegen fuer Apps bereit.

**Font**: unveraendert die 8x16-Bitmap (`Framebuffer::draw_char`); kein TTF.

Screenshot des Live-Systems: `build/system7.png` (Menueleiste, zwei Fenster,
Startmenue, Uhr/Datum).

## 6a. Symptom 7 (Macintosh-Look)

`theme=symptom7` ist die farbige Variante derselben Macintosh-Chrome:
`ThemeName::Symptom7`, `Palette::symptom7()` (Flag `Palette::system7` **und**
`Palette::symptom7`), `Theme::from_name("symptom7")`, Radius 0.

- Chrome/Desktop `#efe8ef`, Dokumentbereich `#ffffff`, 1-px-Rahmen
  `#000000`; Titel-Highlight `#cfc8ff`, Streifen `#707070`, Unterkante
  `#a0a0d0` (aus dem Original-`gtk.css`/`xfwm4`).
- 23-px-Titelbody + 1-px-Trennlinie im 24-px-WM-Band; Close-/Zoom-Box
  13x13 bei x+10; aktive Titelstreifen, inaktive ohne Streifen; Titel
  zentriert und schwarz.
- **Kein** Schlagschatten (`Palette::shadow == desktop`,
  `Theme::shadow_width() == 0`); Buttons 1-px-Rahmen/weiss, Scroll-Trough
  gepunktet (`#dddddd`/`#777777`), Auswahl schwarz mit weisser Schrift.
- Eigener Renderpfad `draw_symptom7_window` (+ Menueleiste, Startmenue,
  Hilfe, Dialog) in `crates/de/src/wm.rs` / `crates/de/src/symptom7.rs`;
  Surface-Clients werden wie im 1-Bit-Look auf Papier/Tinte reduziert.
- Persistenz wie System 7: `theme=symptom7` in `settings.conf`, Live-Umschaltung
  im 1-s-Takt.

### Theme-Auswahl und Persistenz

- `ThemeName::ALL` = Orchis Dark, Classic, Orchis Light, System 7, Symptom 7;
  die Settings-Zeile „Design" zyklisch alle fuenf Namen,
- `Settings::theme` wird als `theme=system7` gespeichert und beim Start
  angewendet; der Desktop pollt die Datei 1x/s und schaltet live um
  (`DeProcess::apply_settings` → `Desktop::set_theme_name`),
- Voraussetzung fuer Persistenz/Live-Umschaltung ist ein gemountetes `/disk`.
  Fehlt es (z. B. weil der Kernel die Datenplatte noch nicht mountet), greift
  nur die Fallback-Datei `/etc/rkos/settings.conf` aus dem System-Paket.

## 7. Grafikkette

`docs/GRAPHICS.md` und `docs/SURFACE.md` sind die verbindlichen APIs:
DE besitzt `/dev/fb0` (RKIO) und den Compositor; Apps zeichnen in Shm-Puffer.
Messwerte und Flaschenhälse: [PERFORMANCE.md](PERFORMANCE.md).

## 8. Tests

| Test | prüft |
|---|---|
| `crates/de` | WM, Resize, Theme, Startmenü, System-7-Pixel, Wallpaper-Anbindung (133) |
| `crates/de-bin` | Prozess-Loop, HID-Input, Settings/Clock, Launcher, Surface-Server, Heap, Wallpaper-Reload (49) |
| `crates/image` | PNG/JPEG-Decode, 1x1/RGBA/RGB, 4096x4096-Ablehnung, Seitenverhaeltnis/Letterbox, mitgelieferte Assets (21) |
| `crates/surface` | Wire, Registry, Damage, Routing, Server-Client (14) |
| `crates/surface-client` | App-Client: Wire, Puffer, Damage, CONFIGURE/Resize, Mock-Server (7) |
| `scripts/qemu-mouse-test.sh` | Maus/Tastatur/Startmenü live |
| `scripts/flicker-test.sh` | Row-Diff, `present_kb` |

## 9. Fehleranzeige

- **DE-Panic:** Der Panic-Handler zeichnet einen roten Bildschirm direkt in den
  gemappten Framebuffer (`DE PANIC`, Datei, Zeile, „Desktop neu starten: F5")
  und haelt den Loop an; das Bild bleibt stehen. Zusaetzlich
  `error de panic at <file>:<line> <message>` im Log.
- **App-Crash:** Endet ein Kind mit Exit-Code != 0 **oder** durch ein Signal
  (Statusbits 0–6; `report_code = 128 + signal`), loggt der DE
  `de: child N crashed (code C, signal S)` und oeffnet ein Fenster
  „App abgestuerzt / Code C / Enter = schliessen" (z. B. Code 139 = SIGSEGV).
- **Geisterfenster:** Jeder Surface-Client meldet seine PID im `HELLO`; der
  Surface-Server merkt sie sich. Einmal pro Sekunde prüft der DE
  `kill(pid, 0)` für Clients, die keine DE-Kinder sind (Apps aus dem Terminal),
  und schließt die Fenster toter PIDs (`de: pid N gone, closing client C`).
  Für eigene Kinder liefert `wait4` den Status, danach räumt `close_pid` die
  Fenster ab (`de: closed windows of dead pid N`).
- **Unbenannte Clients:** Fehlt der `HELLO`-Name oder ist er nur `app`,
  `rkos-app` oder `surface`, zeigt der Titel „unbenannt".
- **Spawn-Fehler:** Schlaegt `clone`/`execve` fehl, loggt das Kind die errno
  (`de: exec <pfad> failed: <errno>`) und der DE zeigt ein Hinweis-Fenster.
- **Socket-Ende:** Verbindungsverlust eines Surface-Clients wird geloggt; das
  zugehoerige Fenster wird ueber `CLOSE`/`DESTROY` und den PID-Sweep
  abgeraeumt.

## 10. Besitzer

Wright (`de-wm`) für DE/de-bin; Prism (`de-flicker`) für Compositor/Row-Diff;
Mosaic (`gfx-core`) für `rkos-gfx`/ramfb; Daedalus (`de-apps`) für Apps.
